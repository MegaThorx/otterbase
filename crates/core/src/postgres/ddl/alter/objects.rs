//! Changes types, sequences, routines, schemas, and what doesn't belong to
//! one, and drops what is gone.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::super::{Stage, id, literal, order, qualified, relation_word, routine_word};
use super::{
    Alter, Key, Node,
    columns::{change_foreign_options, highest, lowest},
    fates::{ColumnFate, part_texts},
    free_order, key, key_of,
    parts::{Mentions, PartKind},
    project::{Class, GONE},
    reference,
};
use crate::{
    catalog::*,
    ddl::{DdlWriter as _, Options, Renames, Warning},
    postgres::ddl::PostgresDdl,
};

pub(super) fn type_word(kind: DataTypeKind) -> &'static str {
    match kind {
        DataTypeKind::Domain => "DOMAIN",
        _ => "TYPE",
    }
}

/// The new state, with what isn't compared taken from the old one. Without
/// that, objects that are made again would lose it.
pub(super) fn settled(from: &Catalog, to: &Catalog, include: Options) -> Catalog {
    let mut to = to.clone();
    if include == Options::default() {
        return to;
    }
    let settle = |owner: Option<(&mut String, &String)>,
                  privileges: Option<(&mut Privileges, &Privileges)>,
                  comment: Option<(&mut Option<String>, &Option<String>)>| {
        if let (false, Some((new, old))) = (include.owners, owner) {
            new.clone_from(old);
        }
        if let (false, Some((new, old))) = (include.privileges, privileges) {
            new.clone_from(old);
        }
        if let (false, Some((new, old))) = (include.comments, comment) {
            new.clone_from(old);
        }
    };
    let nothing = Privileges::default();
    for schema in &mut to.schemas {
        let old = from.schema(&schema.name).cloned();
        let known = old.is_some();
        let old = old.unwrap_or_default();
        let schema = Arc::make_mut(schema);
        if known {
            settle(
                Some((&mut schema.owner, &old.owner)),
                Some((&mut schema.privileges, &old.privileges)),
                Some((&mut schema.comment, &old.comment)),
            );
            if !include.privileges {
                schema
                    .default_privileges
                    .clone_from(&old.default_privileges);
            }
        }
        for new in &mut schema.types {
            let Some(old) = old.data_type(&new.name) else {
                continue;
            };
            settle(
                Some((&mut new.owner, &old.owner)),
                Some((&mut new.privileges, &old.privileges)),
                Some((&mut new.comment, &old.comment)),
            );
            for field in &mut new.fields {
                let old = old.fields.iter().find(|other| other.name == field.name);
                let old = old.and_then(|old| old.comment.clone());
                settle(None, None, Some((&mut field.comment, &old)));
            }
        }
        for new in &mut schema.sequences {
            if let Some(old) = old.sequence(&new.name) {
                settle(
                    Some((&mut new.owner, &old.owner)),
                    Some((&mut new.privileges, &old.privileges)),
                    Some((&mut new.comment, &old.comment)),
                );
            }
        }
        for new in &mut schema.routines {
            if let Some(old) = old.routine(ObjectKind::Routine(new.kind), &new.name, &new.signature)
            {
                settle(
                    Some((&mut new.owner, &old.owner)),
                    Some((&mut new.privileges, &old.privileges)),
                    Some((&mut new.comment, &old.comment)),
                );
            }
        }
        for new in &mut schema.relations {
            let Some(old) = old.relation(&new.name) else {
                continue;
            };
            settle(
                Some((&mut new.owner, &old.owner)),
                Some((&mut new.privileges, &old.privileges)),
                Some((&mut new.comment, &old.comment)),
            );
            for column in &mut new.columns {
                let old = old.column(&column.name);
                let privileges = old.map_or(&nothing, |old| &old.privileges);
                let comment = old.and_then(|old| old.comment.clone());
                settle(
                    None,
                    Some((&mut column.privileges, privileges)),
                    Some((&mut column.comment, &comment)),
                );
            }
            if include.comments {
                continue;
            }
            macro_rules! parts {
                ($($list:ident),*) => {$(
                    for part in &mut new.$list {
                        let old = old.$list.iter().find(|other| other.name == part.name);
                        part.comment = old.and_then(|old| old.comment.clone());
                    }
                )*};
            }
            parts!(
                constraints,
                foreign_keys,
                indexes,
                triggers,
                policies,
                rules,
                statistics
            );
        }
    }
    to
}

impl<'a, 'f> Alter<'a, 'f>
where
    'a: 'f,
{
    pub(super) fn change_comment(
        &mut self,
        target: &str,
        old: &Option<String>,
        new: &Option<String>,
    ) {
        if old == new {
            return;
        }
        match new {
            Some(_) => self.writer.comment(Stage::Comments, target, new.as_deref()),
            None => self
                .writer
                .write(Stage::Comments, format!("COMMENT ON {target} IS NULL")),
        }
    }

    pub(super) fn change_owner(&mut self, target: &str, old: &str, new: &str) {
        if old != new {
            self.writer.owner(Stage::Create, target, new);
        }
    }

    pub(super) fn change_privileges(
        &mut self,
        target: &str,
        columns: &str,
        old: &Privileges,
        new: &Privileges,
    ) {
        if old == new {
            return;
        }
        let without = |all: &[Grant], known: &[Grant]| -> Vec<Grant> {
            let left = all.iter().filter(|grant| !known.contains(grant));
            left.cloned().collect()
        };
        let mut change = Privileges {
            granted: without(&new.granted, &old.granted),
            revoked: without(&new.revoked, &old.revoked),
            unread: false,
        };
        change.revoked.extend(without(&old.granted, &new.granted));
        for grant in &mut change.revoked {
            grant.grantable = false;
        }
        change.granted.extend(without(&old.revoked, &new.revoked));
        self.writer
            .column_privileges(Stage::Create, target, columns, &change);
    }

    pub(super) fn change_type(&mut self, schema: &'a Schema, old: &'f DataType, new: &'a DataType) {
        let name = ObjectName::new(schema.name.clone(), new.name.clone());
        self.writer.object = ObjectRef::new(ObjectKind::Type(new.kind), name.clone());
        let word = type_word(new.kind);
        let target = format!("{word} {}", qualified(&name));
        match new.kind {
            DataTypeKind::Enum => self.add_labels(&name, old, new),
            DataTypeKind::Composite => {
                for field in &old.fields {
                    if !new.fields.iter().any(|other| other.name == field.name) {
                        self.clause_with(
                            format!("DROP ATTRIBUTE {}", id(&field.name)),
                            vec![Warning::LosesData(format!(
                                "The values of {} are lost.",
                                field.name
                            ))],
                        );
                    }
                }
                for field in &new.fields {
                    let collation = field.collation.as_ref();
                    let collation = collation.map_or(String::new(), |c| format!(" COLLATE {c}"));
                    let (name, type_name) = (id(&field.name), &field.type_name);
                    match old.fields.iter().find(|other| other.name == field.name) {
                        None => self.clause(format!("ADD ATTRIBUTE {name} {type_name}{collation}")),
                        Some(old)
                            if old.type_name != field.type_name
                                || old.collation != field.collation =>
                        {
                            self.clause(format!(
                                "ALTER ATTRIBUTE {name} TYPE {type_name}{collation}"
                            ));
                        }
                        Some(_) => {}
                    }
                }
                self.flush(Stage::Create, &target);
            }
            DataTypeKind::Domain => {
                if let (Some(old), Some(new)) = (&old.domain, &new.domain) {
                    self.change_domain(&name, &target, old, new);
                }
            }
            DataTypeKind::Range | DataTypeKind::Base => {}
        }
        self.change_owner(&target, &old.owner, &new.owner);
        let on = format!("TYPE {}", qualified(&name));
        self.change_privileges(&on, "", &old.privileges, &new.privileges);
        self.change_comment(&target, &old.comment, &new.comment);
        for field in &new.fields {
            let old = old.fields.iter().find(|other| other.name == field.name);
            let old = old.and_then(|old| old.comment.clone());
            let target = format!("COLUMN {}.{}", qualified(&name), id(&field.name));
            self.change_comment(&target, &old, &field.comment);
        }
    }

    fn add_labels(&mut self, name: &ObjectName, old: &DataType, new: &DataType) {
        let added: Vec<&String> = new
            .labels
            .iter()
            .filter(|label| !old.labels.contains(label))
            .collect();
        if added.is_empty() {
            return;
        }
        // A transaction can't use a label that it has added.
        let used = added.iter().any(|label| {
            let label = format!("{}::{}", literal(label), qualified(name));
            self.to_nodes.iter().any(|node| uses(node, &label))
        });
        let key = (Class::Type, name.clone(), String::new());
        let before = self.old.objects.get(&key);
        let before = before.map_or_else(|| name.clone(), |object| object.name.clone());
        let known = self.before.schema(&before.schema);
        let known = known.and_then(|schema| schema.data_type(&before.name));
        // First, everything still has its old name.
        let as_it_was = |label: &String| {
            let place = old.labels.iter().position(|other| other == label);
            let was = place.and_then(|place| known?.labels.get(place));
            literal(was.unwrap_or(label))
        };
        for (ix, label) in new.labels.iter().enumerate() {
            if old.labels.contains(label) {
                continue;
            }
            let place = |shown: &dyn Fn(&String) -> String| {
                let after = ix.checked_sub(1).and_then(|ix| new.labels.get(ix));
                let last = old.labels.last();
                if after.is_some() && after == last
                    || after.is_some_and(|after| {
                        !old.labels.contains(after)
                            && new.labels[ix..].iter().all(|l| added.contains(&l))
                    })
                {
                    // At the end, where it goes anyway.
                    return String::new();
                }
                match after {
                    Some(after) => format!(" AFTER {}", shown(after)),
                    None => match new.labels.iter().find(|label| old.labels.contains(label)) {
                        Some(first) => format!(" BEFORE {}", shown(first)),
                        None => String::new(),
                    },
                }
            };
            let text = literal(label);
            match used {
                true => {
                    let place = place(&as_it_was);
                    let name = qualified(&before);
                    let sql = format!("ALTER TYPE {name} ADD VALUE {text}{place}");
                    self.writer.write(Stage::First, sql);
                    if let Some((_, step)) = self.writer.steps.last_mut() {
                        step.alone = true;
                    }
                }
                false => {
                    let place = place(&|label| literal(label));
                    let name = qualified(name);
                    let sql = format!("ALTER TYPE {name} ADD VALUE {text}{place}");
                    self.writer.write(Stage::Create, sql);
                }
            }
        }
    }

    fn change_domain(&mut self, name: &ObjectName, target: &str, old: &Domain, new: &Domain) {
        let is_early = |check: &String| {
            self.fates
                .domain_checks
                .contains(&(name.clone(), check.clone()))
        };
        let mut statements: Vec<(String, Vec<Warning>)> = Vec::new();
        let mut left: Vec<&(String, String)> = Vec::new();
        for check in &old.checks {
            let stays = new.checks.contains(check) && !is_early(&check.0);
            if !stays && !is_early(&check.0) {
                left.push(check);
            }
        }
        let mut added: Vec<&(String, String)> = new
            .checks
            .iter()
            .filter(|check| !old.checks.contains(check) || is_early(&check.0))
            .collect();
        for (was, definition) in left {
            let same = added.iter().position(|(is, other)| {
                other == definition && !old.checks.iter().any(|(name, _)| name == is)
            });
            match same {
                Some(ix) => {
                    let (is, _) = added.remove(ix);
                    let change = format!("RENAME CONSTRAINT {} TO {}", id(was), id(is));
                    statements.push((change, Vec::new()));
                }
                None => statements.push((format!("DROP CONSTRAINT {}", id(was)), Vec::new())),
            }
        }
        let is_early = self.fates.defaults.contains(&(name.clone(), String::new()));
        let before = old.default.as_ref().filter(|_| !is_early);
        if before != new.default.as_ref() {
            let change = match &new.default {
                Some(default) => format!("SET DEFAULT {default}"),
                None => "DROP DEFAULT".to_owned(),
            };
            statements.push((change, Vec::new()));
        }
        let checked = |text: &str| vec![Warning::Scans, Warning::MayFail(text.to_owned())];
        match (old.nullable, new.nullable) {
            (true, false) => statements.push((
                "SET NOT NULL".to_owned(),
                checked("Fails if a column with this type is empty in any row."),
            )),
            (false, true) => statements.push(("DROP NOT NULL".to_owned(), Vec::new())),
            _ => {}
        }
        for (check, definition) in added {
            let line = match check.is_empty() {
                true => format!("ADD {definition}"),
                false => format!("ADD CONSTRAINT {} {definition}", id(check)),
            };
            statements.push((
                line,
                checked("Fails if a column with this type has values that break the rule."),
            ));
        }
        for (change, warnings) in statements {
            self.writer
                .write_with(Stage::Create, format!("ALTER {target} {change}"), warnings);
        }
    }

    pub(super) fn change_sequence(
        &mut self,
        schema: &'a Schema,
        old: &'f Sequence,
        new: &'a Sequence,
    ) {
        self.change_counting(schema, old, new);
        if old.owned_by != new.owned_by {
            let name = ObjectName::new(schema.name.clone(), new.name.clone());
            let owner = match &new.owned_by {
                Some((table, column)) => format!("{}.{}", qualified(table), id(column)),
                None => "NONE".to_owned(),
            };
            self.writer.write(
                Stage::Complete,
                format!("ALTER SEQUENCE {} OWNED BY {owner}", qualified(&name)),
            );
        }
    }

    pub(super) fn change_counting(&mut self, schema: &Schema, old: &Sequence, new: &Sequence) {
        let name = ObjectName::new(schema.name.clone(), new.name.clone());
        self.writer.object = ObjectRef::new(ObjectKind::Sequence, name.clone());
        let target = format!("SEQUENCE {}", qualified(&name));
        let mut changes = Vec::new();
        let mut before = (old.min, old.max);
        if old.type_name != new.type_name {
            changes.push(format!("AS {}", new.type_name));
            // The server keeps limits only if somebody chose them.
            if before.1 == highest(&old.type_name) {
                before.1 = highest(&new.type_name);
            }
            if before.0 == lowest(&old.type_name) {
                before.0 = lowest(&new.type_name);
            }
        }
        let mut add = |word: &str, old: i64, new: i64| {
            if old != new {
                changes.push(format!("{word} {new}"));
            }
        };
        add("INCREMENT BY", old.increment, new.increment);
        add("MINVALUE", before.0, new.min);
        add("MAXVALUE", before.1, new.max);
        add("START WITH", old.start, new.start);
        add("CACHE", old.cache, new.cache);
        if old.cycles != new.cycles {
            changes.push(if new.cycles { "CYCLE" } else { "NO CYCLE" }.to_owned());
        }
        if !changes.is_empty() {
            let changes = changes.join(" ");
            let stage = if new.identity {
                Stage::Complete
            } else {
                Stage::Create
            };
            self.writer
                .write(stage, format!("ALTER {target} {changes}"));
        }
        if old.unlogged != new.unlogged && !new.identity {
            let word = if new.unlogged { "UNLOGGED" } else { "LOGGED" };
            self.writer
                .write(Stage::Create, format!("ALTER {target} SET {word}"));
        }
        // The owner of a table has its sequences as well.
        if new.owned_by.is_none() || new.owned_by != old.owned_by && !new.identity {
            self.change_owner(&target, &old.owner, &new.owner);
        }
        self.change_privileges(&target, "", &old.privileges, &new.privileges);
        self.change_comment(&target, &old.comment, &new.comment);
    }

    pub(super) fn new_sequence(&mut self, schema: &'a Schema, sequence: &'a Sequence) {
        // `ADD COLUMN … serial` makes it, but only for a column that is new.
        let kept = sequence.owned_by.as_ref().filter(|(table, column)| {
            let key = (Class::Relation, table.clone(), String::new());
            let old = self.from.relation(table).filter(|_| self.stays(&key));
            old.is_some_and(|old| old.column(column).is_some())
                && self.fates.column(table, column) != Some(ColumnFate::Again)
        });
        let Some((table, column)) = kept else {
            self.writer.sequence(schema, sequence);
            self.writer.sequence_owner(schema, sequence);
            return;
        };
        let bare = Sequence {
            owned_by: None,
            ..sequence.clone()
        };
        self.writer.sequence(schema, &bare);
        let name = ObjectName::new(schema.name.clone(), sequence.name.clone());
        let (target, name) = (qualified(table), qualified(&name));
        let column = id(column);
        self.writer.write(
            Stage::Complete,
            format!("ALTER SEQUENCE {name} OWNED BY {target}.{column}"),
        );
        let sequence = literal(&name);
        self.writer.write(
            Stage::Complete,
            format!(
                "SELECT setval({sequence}, max({column})) FROM {target} HAVING max({column}) > 0"
            ),
        );
    }

    pub(super) fn change_routine(
        &mut self,
        schema: &'a Schema,
        old: &'f Routine,
        new: &'a Routine,
    ) {
        let name = ObjectName::new(schema.name.clone(), new.name.clone());
        let object = ObjectRef::new(ObjectKind::Routine(new.kind), name.clone());
        self.writer.object = object.with_detail(new.signature.clone());
        let text = |routine: &Routine| {
            let definition = routine.definition.as_deref().unwrap_or_default();
            definition.trim_end().to_owned()
        };
        if self.writer.texts.contains_key(&self.writer.object) || text(old) != text(new) {
            self.writer.create_object(Stage::Create, text(new));
        }
        let word = routine_word(new.kind);
        let target = format!("{word} {}({})", qualified(&name), new.signature);
        self.change_owner(&target, &old.owner, &new.owner);
        self.change_privileges(&target, "", &old.privileges, &new.privileges);
        self.change_comment(&target, &old.comment, &new.comment);
    }

    /// Everything that has to go first, under its old name.
    pub(super) fn drops(&mut self) {
        let to: HashMap<Key, &Node<'a>> =
            self.to_nodes.iter().map(|node| (key(node), node)).collect();
        let mut kept = Vec::new();
        for node in self.from_nodes {
            let key = key(node);
            if let (Node::Relation(_, old), Some(Node::Relation(_, new))) = (node, to.get(&key))
                && self.stays(&key)
            {
                kept.push((self.old_object(node), key.1, *old, *new));
            }
        }
        // Otherwise the parents would take parts of them along.
        for (object, name, old, new) in &kept {
            self.leave_parents(object, name, old, new);
        }
        for (object, name, old, new) in &kept {
            self.drop_parts(object, name, old, new, false);
        }
        let mut domains: Vec<_> = self.fates.domain_checks.iter().cloned().collect();
        domains.sort();
        let defaults = self.fates.defaults.iter();
        let defaults = defaults.filter(|(_, column)| column.is_empty());
        let mut defaults: Vec<_> = defaults.cloned().collect();
        defaults.sort();
        let changes = domains.iter().map(|(name, check)| {
            let change = format!("DROP CONSTRAINT {}", id(check));
            (name.clone(), change)
        });
        let defaults = defaults
            .iter()
            .map(|(name, _)| (name.clone(), "DROP DEFAULT".to_owned()));
        for (name, change) in changes.chain(defaults).collect::<Vec<_>>() {
            let key = (Class::Type, name.clone(), String::new());
            if !self.stays(&key) {
                continue;
            }
            let old = self.old.objects.get(&key).cloned();
            let old =
                old.unwrap_or_else(|| ObjectRef::new(ObjectKind::Type(DataTypeKind::Domain), name));
            let target = qualified(&old.name);
            self.writer.object = old;
            self.writer
                .write(Stage::Drop, format!("ALTER DOMAIN {target} {change}"));
        }
        self.drop_objects(&to);
        for (object, name, old, new) in &kept {
            self.drop_parts(object, name, old, new, true);
        }
    }

    fn leave_parents(
        &mut self,
        object: &ObjectRef,
        name: &ObjectName,
        old: &Relation,
        new: &Relation,
    ) {
        if !self.fates.moved.contains(name) {
            return;
        }
        let table = qualified(&object.name);
        self.writer.object = object.clone();
        let old_name = |parent: &ObjectName| {
            let key = (Class::Relation, parent.clone(), String::new());
            let known = self.old.objects.get(&key);
            qualified(known.map_or(parent, |object| &object.name))
        };
        let mut statements = Vec::new();
        for parent in &old.inherits {
            let key = (Class::Relation, parent.clone(), String::new());
            if !new.inherits.contains(parent) || !self.stays(&key) {
                statements.push(format!(
                    "ALTER TABLE {table} NO INHERIT {}",
                    old_name(parent)
                ));
            }
        }
        if let Some(partition) = &old.partition_of {
            let parent = old_name(&partition.parent);
            statements.push(format!("ALTER TABLE {parent} DETACH PARTITION {table}"));
        }
        for statement in statements {
            self.writer.write(Stage::Drop, statement);
        }
    }

    fn drop_objects(&mut self, to: &HashMap<Key, &Node<'a>>) {
        let gone: Vec<&Node<'f>> = self
            .from_nodes
            .iter()
            .filter(|node| {
                let key = key(node);
                self.fates.is_removed(&key) && !self.goes_along(node)
            })
            .collect();
        let places: HashMap<Key, usize> = gone
            .iter()
            .enumerate()
            .map(|(ix, node)| (key(node), ix))
            .collect();
        let at = |name: &ObjectName| {
            let key = (Class::Relation, name.clone(), String::new());
            places.get(&key).copied()
        };
        let mut by_name: HashMap<ObjectName, Vec<usize>> = HashMap::new();
        for (ix, node) in gone.iter().enumerate() {
            if !matches!(node, Node::Type(..)) {
                by_name.entry(key(node).1).or_default().push(ix);
            }
        }
        // What tables and views need, and what of that can be dropped alone.
        let mut loose: HashSet<(usize, usize)> = HashSet::new();
        let mut needs: Vec<Vec<usize>> = Vec::new();
        for (ix, node) in gone.iter().enumerate() {
            let own = |objects: &[ObjectRef]| -> Vec<usize> {
                let keys = objects.iter().map(key_of);
                keys.filter_map(|key| places.get(&key).copied()).collect()
            };
            needs.push(match node {
                Node::Type(_, t) => own(&t.depends_on),
                Node::Sequence(..) => Vec::new(),
                Node::Routine(_, r) => own(&r.depends_on),
                Node::Relation(_, r) => {
                    let mut needs = own(&r.depends_on);
                    needs.extend(r.inherits.iter().filter_map(at));
                    needs.extend(r.partition_of.iter().filter_map(|p| at(&p.parent)));
                    let is_table =
                        !matches!(r.kind, RelationKind::View | RelationKind::MaterializedView);
                    let routine = |need: &&usize| matches!(gone[**need], Node::Routine(..));
                    let routines = needs.iter().filter(|need| is_table && routine(need));
                    loose.extend(routines.map(|need| (ix, *need)));
                    let mut parts: Vec<usize> = Vec::new();
                    parts.extend(r.foreign_keys.iter().filter_map(|k| at(&k.references)));
                    for (_, mentions) in part_texts(&key(node).1, r) {
                        let named = mentions.objects.iter();
                        parts.extend(named.filter_map(|name| by_name.get(name)).flatten());
                    }
                    parts.retain(|need| *need != ix && !needs.contains(need));
                    loose.extend(parts.iter().map(|need| (ix, *need)));
                    needs.extend(parts);
                    needs
                }
            });
        }
        let order = order::order(&needs, |node, need| loose.contains(&(node, need)));
        let mut deferred: Vec<usize> = order.deferred.iter().copied().collect();
        deferred.sort_unstable();
        for ix in deferred {
            self.break_circle(gone[ix], &places);
        }
        // Columns can use a type until they are changed or dropped, and what it
        // needs has to stay as long.
        let mut late: HashSet<usize> = HashSet::new();
        for ix in order.nodes.iter().rev() {
            match gone[*ix] {
                Node::Type(_, t) if t.kind == DataTypeKind::Base => {}
                Node::Type(..) => _ = late.insert(*ix),
                _ => {}
            }
            if late.contains(ix) {
                let needs = needs[*ix].iter();
                late.extend(needs.filter(|need| !to.contains_key(&key(gone[**need]))));
            }
        }
        for ix in order.nodes.iter().rev() {
            let node = gone[*ix];
            let key = key(node);
            let mut object = self.old_object(node);
            let stage = match late.contains(ix) {
                true => Stage::Cleanup,
                false => Stage::Drop,
            };
            if stage == Stage::Cleanup {
                object.name = key.1.clone();
            }
            let mut end = "";
            let mut warnings = Vec::new();
            match node {
                Node::Type(_, data_type) if data_type.kind == DataTypeKind::Base => {
                    end = " CASCADE"
                }
                Node::Type(..) => {
                    if let Some(aside) = self.fates.aside.get(&key) {
                        object.name.name.clone_from(aside);
                    }
                }
                Node::Relation(_, relation) => {
                    let has_rows = matches!(
                        relation.kind,
                        RelationKind::Table | RelationKind::PartitionedTable
                    );
                    if has_rows {
                        warnings.push(Warning::LosesData(format!(
                            "All rows of {} are lost.",
                            object.name.name
                        )));
                    }
                }
                _ => {}
            }
            let sql = PostgresDdl.drop(&object) + end;
            // What comes back goes by the name of the new one.
            self.writer.object = to.get(&key).map_or(object, |node| reference(node));
            self.writer.write_with(stage, sql, warnings);
        }
    }

    /// Whether dropping something else drops it as well.
    fn goes_along(&self, node: &Node) -> bool {
        match node {
            Node::Sequence(_, sequence) => {
                sequence.owned_by.as_ref().is_some_and(|(table, column)| {
                    let key = (Class::Relation, table.clone(), String::new());
                    self.fates.is_removed(&key)
                        || self.fates.column(table, column) == Some(ColumnFate::Gone)
                })
            }
            // The functions of a type like the built-in ones.
            Node::Routine(..) => {
                let key = key(node);
                self.from_nodes.iter().any(|other| {
                    let Node::Type(_, data_type) = other else {
                        return false;
                    };
                    data_type.kind == DataTypeKind::Base
                        && self.fates.is_removed(&super::key(other))
                        && data_type.depends_on.iter().any(|need| key_of(need) == key)
                })
            }
            _ => false,
        }
    }

    /// Drops what makes tables and routines need each other.
    fn break_circle(&mut self, node: &Node<'f>, gone: &HashMap<Key, usize>) {
        let Node::Relation(_, relation) = node else {
            return;
        };
        let object = self.old_object(node);
        let name = key(node).1;
        let names: HashSet<&ObjectName> = gone
            .keys()
            .filter(|key| key.0 != Class::Type && key.1 != name)
            .map(|key| &key.1)
            .collect();
        let is_gone = |sql: &str| {
            let mentions = Mentions::of(sql);
            mentions.objects.iter().any(|name| names.contains(name))
        };
        let on = qualified(&object.name);
        self.writer.object = object.clone();
        for ((_, kind, part), mentions) in part_texts(&name, relation) {
            let word = match kind {
                PartKind::Trigger => "TRIGGER",
                PartKind::Policy => "POLICY",
                PartKind::Rule => "RULE",
                _ => continue,
            };
            if mentions.objects.iter().any(|name| names.contains(name)) {
                self.writer
                    .write(Stage::Drop, format!("DROP {word} {} ON {on}", id(&part)));
            }
        }
        for key in relation.foreign_keys.iter().filter(|key| !key.inherited) {
            let target = (Class::Relation, key.references.clone(), String::new());
            if key.references != name && gone.contains_key(&target) {
                self.clause(format!("DROP CONSTRAINT {}", id(&key.name)));
            }
        }
        for constraint in relation.constraints.iter().filter(|c| !c.inherited) {
            if is_gone(&constraint.definition) {
                self.clause(format!("DROP CONSTRAINT {}", id(&constraint.name)));
            }
        }
        for column in relation.columns.iter().filter(|column| !column.inherited) {
            let column_name = id(&self.old_column(&name, &column.name));
            match &column.generated {
                Generated::Stored(sql) | Generated::Virtual(sql) if is_gone(sql) => {
                    self.clause(format!("DROP COLUMN {column_name}"));
                }
                Generated::No if column.default.as_deref().is_some_and(is_gone) => {
                    self.clause(format!("ALTER COLUMN {column_name} DROP DEFAULT"));
                }
                _ => {}
            }
        }
        let target = format!(
            "{} {}",
            relation_word(relation.kind),
            qualified(&object.name)
        );
        self.writer.object = object;
        self.flush(Stage::Drop, &target);
    }

    pub(super) fn schemas(&mut self, renames: &Renames) {
        let mut pairs = Vec::new();
        for (object, new) in &renames.objects {
            if object.kind == ObjectKind::Schema && object.name.schema != new.schema {
                pairs.push((object.name.schema.clone(), new.schema.clone()));
            }
        }
        for (old, new) in free_order(pairs, |old| format!("{old}_swap")) {
            self.writer.object = ObjectRef::schema(new.clone());
            self.writer.write(
                Stage::RenameSchemas,
                format!("ALTER SCHEMA {} RENAME TO {}", id(&old), id(&new)),
            );
        }
        let user = |schema: &&Arc<Schema>| !schema.system && schema.extension.is_none();
        for new in self.to.schemas.iter().filter(user) {
            let Some(old) = self.from.schema(&new.name) else {
                self.writer.options = self.options.include;
                self.writer.schema(new);
                continue;
            };
            self.writer.options = Options::default();
            self.writer.object = ObjectRef::schema(new.name.clone());
            let target = format!("SCHEMA {}", id(&new.name));
            self.change_owner(&target, &old.owner, &new.owner);
            self.change_privileges(&target, "", &old.privileges, &new.privileges);
            self.change_comment(&target, &old.comment, &new.comment);
            self.change_default_privileges(old, new);
        }
        for old in self.from.schemas.iter().filter(user) {
            if self.to.schema(&old.name).is_some() || !old.loaded {
                continue;
            }
            let (name, stage) = match old.name.strip_suffix(GONE) {
                Some(name) => (name, Stage::Drop),
                None => (old.name.as_str(), Stage::Cleanup),
            };
            self.writer.object = ObjectRef::schema(name);
            self.gone_schemas.push((
                stage,
                self.writer.object.clone(),
                format!("DROP SCHEMA {}", id(name)),
            ));
        }
    }

    /// Once their contents are gone.
    pub(super) fn drop_schemas(&mut self) {
        for (stage, object, sql) in std::mem::take(&mut self.gone_schemas) {
            self.writer.object = object;
            self.writer.write(stage, sql);
        }
    }

    fn change_default_privileges(&mut self, old: &Schema, new: &Schema) {
        let nothing = Privileges::default();
        let mut all: Vec<(&String, &String)> = Vec::new();
        for default in old.default_privileges.iter().chain(&new.default_privileges) {
            let at = (&default.role, &default.objects);
            if !all.contains(&at) {
                all.push(at);
            }
        }
        for (role, objects) in all {
            let find = |schema: &'_ Schema| {
                let mut defaults = schema.default_privileges.iter();
                let found = defaults.find(|d| (&d.role, &d.objects) == (role, objects));
                found.map_or_else(|| nothing.clone(), |found| found.privileges.clone())
            };
            let start = self.writer.steps.len();
            self.change_privileges(objects, "", &find(old), &find(new));
            for (stage, step) in &mut self.writer.steps[start..] {
                *stage = Stage::Last;
                step.step.sql = format!(
                    "ALTER DEFAULT PRIVILEGES FOR ROLE {} IN SCHEMA {} {}",
                    id(role),
                    id(&new.name),
                    step.step.sql
                );
            }
        }
    }

    /// Extensions, foreign servers, and publications.
    pub(super) fn server(&mut self) {
        let (Some(from), Some(to)) = (&self.from.server, &self.to.server) else {
            return;
        };
        self.writer.options = self.options.include;
        let include = self.options.include;
        for new in &to.extensions {
            let object = ObjectRef::server(ObjectKind::Extension, new.name.clone());
            let name = id(&new.name);
            let Some(old) = from.extensions.iter().find(|old| old.name == new.name) else {
                self.writer.extension(new);
                continue;
            };
            self.writer.object = object;
            if old.version != new.version && !new.version.is_empty() {
                let version = literal(&new.version);
                self.writer.write(
                    Stage::Before,
                    format!("ALTER EXTENSION {name} UPDATE TO {version}"),
                );
            }
            if old.schema != new.schema {
                let schema = id(&new.schema);
                self.writer.write(
                    Stage::Before,
                    format!("ALTER EXTENSION {name} SET SCHEMA {schema}"),
                );
            }
            if include.comments {
                self.change_comment(&format!("EXTENSION {name}"), &old.comment, &new.comment);
            }
        }
        for new in &to.foreign_servers {
            let Some(old) = from.foreign_servers.iter().find(|old| old.name == new.name) else {
                self.writer.foreign_server(new);
                continue;
            };
            self.writer.object = ObjectRef::server(ObjectKind::ForeignServer, new.name.clone());
            let name = id(&new.name);
            let mut change = String::new();
            if old.version != new.version {
                let version = new.version.as_deref().map_or("NULL".to_owned(), literal);
                change += &format!(" VERSION {version}");
            }
            if old.options != new.options {
                change += &format!(" {}", change_foreign_options(&old.options, &new.options));
            }
            if !change.is_empty() {
                self.writer
                    .write(Stage::Before, format!("ALTER SERVER {name}{change}"));
            }
            if include.owners {
                self.change_owner(&format!("SERVER {name}"), &old.owner, &new.owner);
            }
            if include.privileges {
                let target = format!("FOREIGN SERVER {name}");
                self.change_privileges(&target, "", &old.privileges, &new.privileges);
            }
            if include.comments {
                self.change_comment(&format!("SERVER {name}"), &old.comment, &new.comment);
            }
        }
        for old in &from.foreign_servers {
            if !to.foreign_servers.iter().any(|new| new.name == old.name) {
                self.writer.object = ObjectRef::server(ObjectKind::ForeignServer, old.name.clone());
                let name = id(&old.name);
                self.writer
                    .write(Stage::Cleanup, format!("DROP SERVER {name}"));
            }
        }
        for old in &from.extensions {
            if !to.extensions.iter().any(|new| new.name == old.name) {
                self.writer.object = ObjectRef::server(ObjectKind::Extension, old.name.clone());
                let name = id(&old.name);
                self.writer
                    .write(Stage::Cleanup, format!("DROP EXTENSION {name}"));
            }
        }
        self.publications(from, to);
    }

    /// They are made again if a column they name changes, which the server
    /// wouldn't allow.
    fn publications(&mut self, from: &ServerObjects, to: &ServerObjects) {
        let include = self.options.include;
        let changed: HashSet<&ObjectName> =
            self.fates.columns.keys().map(|(table, _)| table).collect();
        for old in &from.publications {
            let new = to.publications.iter().find(|new| new.name == old.name);
            let is_touched = old.contents.iter().any(|item| {
                item.contains(" (")
                    && Mentions::of(item)
                        .objects
                        .iter()
                        .any(|t| changed.contains(t))
            });
            let same = |new: &Publication| {
                (&old.contents, old.all_tables, &old.operations, old.via_root)
                    == (&new.contents, new.all_tables, &new.operations, new.via_root)
            };
            let target = format!("PUBLICATION {}", id(&old.name));
            if let Some(new) = new.filter(|new| same(new) && !is_touched) {
                self.writer.object = ObjectRef::server(ObjectKind::Publication, old.name.clone());
                if include.owners {
                    self.change_owner(&target, &old.owner, &new.owner);
                }
                if include.comments {
                    self.change_comment(&target, &old.comment, &new.comment);
                }
                continue;
            }
            self.writer.object = ObjectRef::server(ObjectKind::Publication, old.name.clone());
            self.writer.write(Stage::Drop, format!("DROP {target}"));
            if let Some(new) = new {
                self.writer.publication(new);
            }
        }
        for new in &to.publications {
            if !from.publications.iter().any(|old| old.name == new.name) {
                self.writer.publication(new);
            }
        }
    }

    /// Labels of enums, of those that are made anew as well, since their rows
    /// move over by label.
    pub(super) fn rename_labels(&mut self) {
        for node in self.from_nodes {
            let Node::Type(_, data_type) = node else {
                continue;
            };
            let key = key(node);
            let old = self.old_object(node);
            let known = self.before.schema(&old.name.schema);
            let known = known.and_then(|schema| schema.data_type(&old.name.name));
            let Some(known) = known.filter(|_| data_type.kind == DataTypeKind::Enum) else {
                continue;
            };
            if self.fates.is_removed(&key) && !self.fates.aside.contains_key(&key) {
                continue;
            }
            let pairs = known.labels.iter().zip(&data_type.labels);
            let pairs = pairs.filter(|(old, new)| old != new);
            let pairs = pairs.map(|(old, new)| (old.clone(), new.clone())).collect();
            let mut name = key.1.clone();
            if let Some(aside) = self.fates.aside.get(&key) {
                name.name.clone_from(aside);
            }
            self.writer.object = ObjectRef::new(ObjectKind::Type(DataTypeKind::Enum), name.clone());
            let name = qualified(&name);
            for (old, new) in free_order(pairs, |old| format!("{old} (swap)")) {
                let (old, new) = (literal(&old), literal(&new));
                self.writer.write(
                    Stage::Rename,
                    format!("ALTER TYPE {name} RENAME VALUE {old} TO {new}"),
                );
            }
        }
    }
}

/// Whether an object can't be created without this label.
fn uses(node: &Node, label: &str) -> bool {
    let has = |sql: &Option<String>| sql.as_ref().is_some_and(|sql| sql.contains(label));
    match node {
        Node::Relation(_, relation) => {
            has(&relation.definition)
                || relation.columns.iter().any(|column| {
                    has(&column.default)
                        || matches!(&column.generated,
                            Generated::Stored(sql) | Generated::Virtual(sql) if sql.contains(label))
                })
                || relation
                    .constraints
                    .iter()
                    .any(|c| c.definition.contains(label))
                || relation
                    .indexes
                    .iter()
                    .any(|i| i.definition.contains(label))
                || relation
                    .triggers
                    .iter()
                    .any(|t| t.definition.contains(label))
                || relation.rules.iter().any(|r| r.definition.contains(label))
                || relation
                    .policies
                    .iter()
                    .any(|p| has(&p.using) || has(&p.check))
                || relation.partition_of.as_ref().is_some_and(|partition| {
                    partition
                        .bound
                        .contains(&label[..label.rfind("::").unwrap_or(0)])
                })
        }
        Node::Routine(_, routine) => has(&routine.definition),
        Node::Type(_, data_type) => data_type.domain.as_ref().is_some_and(|domain| {
            has(&domain.default) || domain.checks.iter().any(|c| c.1.contains(label))
        }),
        Node::Sequence(..) => false,
    }
}
