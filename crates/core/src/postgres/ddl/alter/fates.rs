//! Finds out what can be changed in place, and what has to be dropped and
//! created again because of something else that changes.

use std::collections::{HashMap, HashSet};

use super::{
    Key, Node,
    columns::{self, is_identity},
    free_name, key, key_of,
    parts::{Mentions, PartKind, Parts},
    project::{Class, GONE},
};
use crate::{
    catalog::*,
    ddl::Change,
    postgres::ddl::parts::{canonical_type, routine_header},
};

/// What happens to a column of a table that stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnFate {
    Gone,
    /// The server computes it, so it can be dropped and added again.
    Again,
    Retyped,
}

pub type ColumnName = (ObjectName, String);
pub type Part = (ObjectName, PartKind, String);

/// Everything goes by its new name.
#[derive(Default)]
pub struct Fates {
    /// Objects that are gone, or dropped and created again.
    removed: HashSet<Key>,
    /// Types that can't be changed while columns use them. They get this name,
    /// and are dropped once the columns have moved over.
    pub aside: HashMap<Key, String>,
    pub columns: HashMap<ColumnName, ColumnFate>,
    /// Columns and domains whose default has to go before something else can,
    /// and is set again. The column is empty for a domain.
    pub defaults: HashSet<ColumnName>,
    /// Columns that go before anything else, since something new has the name
    /// of their sequence.
    early: HashSet<ColumnName>,
    /// Parts that are dropped before anything else and added again.
    pub parts: HashSet<Part>,
    /// Checks of domains, the same way.
    pub domain_checks: HashSet<ColumnName>,
    /// Tables that stay but leave the table they belong to.
    pub moved: HashSet<ObjectName>,
    /// Tables that get a primary or unique key.
    new_keys: HashSet<ObjectName>,
    /// What of the tables is dropped and doesn't come back like that.
    gone_parts: HashSet<Part>,
    /// The names of what is removed or aside.
    dead: HashSet<ObjectName>,
}

impl Fates {
    pub fn is_removed(&self, key: &Key) -> bool {
        self.removed.contains(key)
    }

    pub fn is_key_new(&self, table: &ObjectName) -> bool {
        self.new_keys.contains(table)
    }

    pub fn is_remade(&self, table: &ObjectName, kind: PartKind, name: &str) -> bool {
        self.parts.contains(&(table.clone(), kind, name.to_owned()))
    }

    pub fn column(&self, table: &ObjectName, column: &str) -> Option<ColumnFate> {
        self.columns
            .get(&(table.clone(), column.to_owned()))
            .copied()
    }

    /// Whether the column has to be out of the way before anything is renamed.
    pub fn is_dropped_early(&self, table: &ObjectName, column: &str) -> bool {
        match self.column(table, column) {
            Some(ColumnFate::Again) => true,
            Some(ColumnFate::Gone) => {
                let at = (table.clone(), column.to_owned());
                column.ends_with(GONE) || self.early.contains(&at)
            }
            _ => false,
        }
    }

    fn remove(&mut self, key: Key) -> bool {
        self.dead.insert(key.1.clone());
        self.removed.insert(key)
    }

    pub fn find<'x>(
        from_nodes: &[Node<'x>],
        to_nodes: &[Node<'x>],
        from: &Catalog,
        change: Change<'_>,
    ) -> Self {
        let mut fates = Self::default();
        let to: HashMap<Key, Node> = to_nodes.iter().map(|node| (key(node), *node)).collect();
        let forced: HashSet<Key> = change.options.recreate.iter().map(key_of).collect();
        let mut kept: Vec<(Key, Node, Node)> = Vec::new();
        let step_aside = |fates: &mut Self, key: &Key| {
            fates.remove(key.clone());
            let name = free_name(&[from, change.to, change.from], &key.1, "old");
            fates.aside.insert(key.clone(), name);
        };
        for node in from_nodes {
            let key = key(node);
            let new = to.get(&key);
            let is_type = key.0 == Class::Type;
            match new {
                Some(new) if !forced.contains(&key) && can_change(node, new) => {
                    kept.push((key, *node, *new));
                }
                Some(_) if is_type => step_aside(&mut fates, &key),
                // A table has a type of the same name.
                None if is_type
                    && (key.1.name.ends_with(GONE)
                        || to.contains_key(&(Class::Relation, key.1.clone(), String::new()))) =>
                {
                    step_aside(&mut fates, &key);
                }
                _ => {
                    fates.remove(key);
                }
            }
        }

        // What the server refuses because of columns that change.
        let tables: Vec<(ObjectName, &Relation, &Relation)> = kept
            .iter()
            .filter_map(|(key, old, new)| match (old, new) {
                (Node::Relation(_, old), Node::Relation(_, new)) => {
                    Some((key.1.clone(), *old, *new))
                }
                _ => None,
            })
            .collect();
        let mut texts: Vec<(Part, Mentions)> = Vec::new();
        for (name, old, new) in &tables {
            fates.compare_table(name, old, new, change.options.major);
            texts.extend(part_texts(name, old));
        }
        fates.free_sequences(from, change.to);
        fates.follow(from, change, &kept, &tables, &texts);
        fates
    }

    fn free_sequences(&mut self, from: &Catalog, to: &Catalog) {
        for schema in &from.schemas {
            let Some(new) = to.schema(&schema.name) else {
                continue;
            };
            for sequence in &schema.sequences {
                let name = sequence.name.strip_suffix(GONE).unwrap_or(&sequence.name);
                let is_taken = new.sequence(name).is_some() || new.relation(name).is_some();
                let Some(owner) = sequence.owned_by.as_ref().filter(|_| is_taken) else {
                    continue;
                };
                if self.columns.get(owner) == Some(&ColumnFate::Gone) {
                    self.early.insert(owner.clone());
                } else if sequence.identity && sequence.name.ends_with(GONE) {
                    self.defaults.insert(owner.clone());
                }
            }
        }
    }

    fn compare_table(&mut self, name: &ObjectName, old: &Relation, new: &Relation, major: u32) {
        let parent = |relation: &Relation| relation.partition_of.clone();
        if parent(old) != parent(new) || old.inherits != new.inherits {
            self.moved.insert(name.clone());
        }
        if matches!(
            old.kind,
            RelationKind::View | RelationKind::MaterializedView
        ) {
            return;
        }
        for column in &old.columns {
            let fate = match new.column(&column.name) {
                None => Some(ColumnFate::Gone),
                Some(new) => column_fate(column, new, major),
            };
            if let Some(fate) = fate {
                self.columns
                    .insert((name.clone(), column.name.clone()), fate);
            }
            // Its sequence has to go before another can have the name.
            let new = new.column(&column.name);
            if is_identity(column)
                && new.is_some_and(|new| !is_identity(new) && new.default.is_some())
            {
                self.defaults.insert((name.clone(), column.name.clone()));
            }
        }
        let parts = Parts::new(old, new, self.moved.contains(name), |_, _| false);
        let is_key = |constraint: &&&Constraint| {
            matches!(
                constraint.kind,
                ConstraintKind::PrimaryKey | ConstraintKind::Unique
            )
        };
        if parts.constraints.new.iter().any(|c| is_key(&c)) {
            self.new_keys.insert(name.clone());
        }
        for constraint in &parts.constraints.gone {
            let part = (name.clone(), PartKind::Constraint, constraint.name.clone());
            self.gone_parts.insert(part);
        }
        for index in &parts.indexes.gone {
            let part = (name.clone(), PartKind::Index, index.name.clone());
            self.gone_parts.insert(part);
        }
    }

    /// Repeats until nothing more is pulled along.
    fn follow(
        &mut self,
        from: &Catalog,
        change: Change<'_>,
        kept: &[(Key, Node, Node)],
        tables: &[(ObjectName, &Relation, &Relation)],
        texts: &[(Part, Mentions)],
    ) {
        let owned: Vec<(ObjectName, ColumnName)> = from
            .schemas
            .iter()
            .flat_map(|schema| schema.sequences.iter().map(move |s| (schema, s)))
            .filter_map(|(schema, sequence)| {
                let name = ObjectName::new(schema.name.clone(), sequence.name.clone());
                Some((name, sequence.owned_by.clone()?))
            })
            .collect();
        // A sequence that is dropped with its column doesn't bother anybody.
        for (name, (table, column)) in &owned {
            let key = (Class::Relation, table.clone(), String::new());
            let goes =
                self.is_removed(&key) || self.column(table, column) == Some(ColumnFate::Gone);
            if goes {
                self.dead.remove(name);
            }
        }
        loop {
            let before = (
                self.removed.len(),
                self.columns.len(),
                self.parts.len(),
                self.defaults.len() + self.domain_checks.len(),
            );
            let retyped = self.columns.len();
            for (key, old, _) in kept {
                if self.is_removed(key) {
                    continue;
                }
                match old {
                    Node::Type(_, data_type) => {
                        self.follow_type(from, change, key, data_type);
                    }
                    Node::Routine(_, routine) => {
                        let definition = routine.definition.as_deref();
                        if self.pulls(&routine.depends_on, definition, tables) {
                            self.remove(key.clone());
                        }
                    }
                    Node::Relation(_, relation)
                        if matches!(
                            relation.kind,
                            RelationKind::View | RelationKind::MaterializedView
                        ) && self.pulls(
                            &relation.depends_on,
                            relation.definition.as_deref(),
                            tables,
                        ) =>
                    {
                        self.remove(key.clone());
                    }
                    _ => {}
                }
            }
            for (name, old, new) in tables {
                if !self.is_removed(&(Class::Relation, name.clone(), String::new())) {
                    self.follow_columns(name, old, new);
                }
            }
            for ((table, kind, name), mentions) in texts {
                let part = (table.clone(), *kind, name.clone());
                if !self.parts.contains(&part) && self.is_touched(table, *kind, mentions) {
                    self.parts.insert(part);
                }
            }
            for (name, old, _) in tables {
                for key in &old.foreign_keys {
                    let part = (name.clone(), PartKind::ForeignKey, key.name.clone());
                    if !self.parts.contains(&part) && self.breaks(name, key, tables) {
                        self.parts.insert(part);
                    }
                }
            }
            let after = (
                self.removed.len(),
                self.columns.len(),
                self.parts.len(),
                self.defaults.len() + self.domain_checks.len(),
            );
            if before == after && retyped == self.columns.len() {
                break;
            }
        }
    }

    fn follow_type(&mut self, from: &Catalog, change: Change<'_>, key: &Key, data_type: &DataType) {
        let needs = data_type.depends_on.iter().map(key_of);
        let dead: Vec<Key> = needs.filter(|key| self.is_removed(key)).collect();
        if dead.is_empty() {
            return;
        }
        if dead.iter().any(|key| key.0 != Class::Routine) {
            self.remove(key.clone());
            let name = free_name(&[from, change.to, change.from], &key.1, "old");
            self.aside.insert(key.clone(), name);
            return;
        }
        // Only checks and defaults of domains use routines.
        let Some(domain) = &data_type.domain else {
            return;
        };
        let is_dead = |sql: &str| {
            let mentions = Mentions::of(sql);
            dead.iter().any(|key| mentions.objects.contains(&key.1))
        };
        if domain.default.as_deref().is_some_and(is_dead) {
            self.defaults.insert((key.1.clone(), String::new()));
        }
        for (check, definition) in &domain.checks {
            if is_dead(definition) {
                self.domain_checks.insert((key.1.clone(), check.clone()));
            }
        }
    }

    /// Whether a view or routine can't stay as it is.
    fn pulls(
        &self,
        needs: &[ObjectRef],
        definition: Option<&str>,
        tables: &[(ObjectName, &Relation, &Relation)],
    ) -> bool {
        let keys: Vec<Key> = needs.iter().map(key_of).collect();
        if keys.iter().any(|key| self.is_removed(key)) {
            return true;
        }
        let changed: Vec<&ColumnName> = self
            .columns
            .keys()
            .filter(|(table, _)| {
                let is_needed = |key: &Key| key.0 == Class::Relation && key.1 == *table;
                keys.iter().any(is_needed)
            })
            .collect();
        let loses_key = || {
            tables.iter().any(|(name, old, _)| {
                keys.iter()
                    .any(|key| key.0 == Class::Relation && key.1 == *name)
                    && old.primary_key().is_some_and(|key| {
                        let part = (name.clone(), PartKind::Constraint, key.name.clone());
                        self.parts.contains(&part) || self.gone_parts.contains(&part)
                    })
            })
        };
        let loses_key = loses_key();
        if changed.is_empty() && !loses_key {
            return false;
        }
        let mentions = Mentions::of(definition.unwrap_or_default());
        changed
            .iter()
            .any(|(_, column)| mentions.words.contains(column))
            // Such a query can rely on the primary key.
            || loses_key && mentions.words.contains("group")
    }

    fn follow_columns(&mut self, name: &ObjectName, old: &Relation, new: &Relation) {
        for column in &old.columns {
            let at = (name.clone(), column.name.clone());
            let new = new.column(&column.name);
            let fate = self.columns.get(&at).copied();
            let mentions = match &column.generated {
                Generated::Stored(sql) | Generated::Virtual(sql) => {
                    let mentions = Mentions::of(sql);
                    let is_touched = self.touches_objects(&mentions)
                        || old.columns.iter().any(|other| {
                            mentions.words.contains(&other.name)
                                && self.column(name, &other.name).is_some()
                        });
                    if is_touched && fate != Some(ColumnFate::Again) {
                        match new.map(|new| &new.generated) {
                            Some(Generated::Stored(_) | Generated::Virtual(_)) => {
                                self.columns.insert(at, ColumnFate::Again);
                            }
                            _ => {
                                self.defaults.insert(at);
                            }
                        }
                    }
                    continue;
                }
                _ => column.default.as_deref().map(Mentions::of),
            };
            if fate.is_none() && self.touches_objects(&Mentions::of(&column.type_name)) {
                self.columns.insert(at.clone(), ColumnFate::Retyped);
            }
            if mentions.is_some_and(|mentions| self.touches_objects(&mentions)) {
                self.defaults.insert(at);
            }
        }
    }

    /// Whether SQL uses something that is dropped.
    pub fn touches(&self, sql: &str) -> bool {
        self.touches_objects(&Mentions::of(sql))
    }

    fn touches_objects(&self, mentions: &Mentions) -> bool {
        // Usually there is nothing at all.
        !self.dead.is_empty()
            && mentions
                .objects
                .iter()
                .any(|object| self.dead.contains(object))
    }

    fn is_touched(&self, table: &ObjectName, kind: PartKind, mentions: &Mentions) -> bool {
        if self.touches_objects(mentions) {
            return true;
        }
        self.columns.iter().any(|((changed, column), fate)| {
            // The server takes care of these when a type changes.
            let follows = matches!(
                kind,
                PartKind::Constraint | PartKind::Index | PartKind::Statistics
            );
            let matters = !follows || *fate == ColumnFate::Again;
            matters
                && (changed == table || mentions.objects.contains(changed))
                && mentions.words.contains(column)
        })
    }

    /// Whether a foreign key can't outlast the changes to what it connects.
    fn breaks(
        &self,
        table: &ObjectName,
        key: &ForeignKey,
        tables: &[(ObjectName, &Relation, &Relation)],
    ) -> bool {
        let target = &key.references;
        if self.is_removed(&(Class::Relation, target.clone(), String::new())) {
            return true;
        }
        let Some((_, other, new_other)) = tables.iter().find(|(name, ..)| name == target) else {
            return false;
        };
        let same = |columns: &mut dyn Iterator<Item = &String>| {
            let columns: HashSet<&String> = columns.collect();
            columns == key.referenced_columns.iter().collect()
        };
        let is_dead = |kind: PartKind, name: &str| {
            let part = (target.clone(), kind, name.to_owned());
            self.parts.contains(&part) || self.gone_parts.contains(&part)
        };
        let loses_key = other.constraints.iter().any(|constraint| {
            matches!(
                constraint.kind,
                ConstraintKind::PrimaryKey | ConstraintKind::Unique
            ) && same(&mut constraint.columns.iter())
                && is_dead(PartKind::Constraint, &constraint.name)
        }) || other.indexes.iter().any(|index| {
            index.unique
                && !index.constraint
                && same(&mut index.columns.iter().flatten())
                && is_dead(PartKind::Index, &index.name)
        });
        let again = |table: &ObjectName, columns: &[String]| {
            columns
                .iter()
                .any(|column| self.column(table, column) == Some(ColumnFate::Again))
        };
        if loses_key || again(table, &key.columns) || again(target, &key.referenced_columns) {
            return true;
        }
        // Both ends change, one after the other. In between they don't fit.
        let ends = key.columns.iter().zip(&key.referenced_columns);
        let own = tables.iter().find(|(name, ..)| name == table);
        ends.into_iter().any(|(column, referenced)| {
            let family =
                |table: &ObjectName, column: &str, relation: Option<(&Relation, &Relation)>| {
                    let changes = self.column(table, column) == Some(ColumnFate::Retyped);
                    let (old, new) = relation?;
                    let (old, new) = (old.column(column)?, new.column(column)?);
                    changes.then(|| {
                        let (old, new) = (
                            canonical_type(&old.type_name),
                            canonical_type(&new.type_name),
                        );
                        is_integer(&old) && is_integer(&new) || is_text(&old) && is_text(&new)
                    })
                };
            let own = family(table, column, own.map(|(_, old, new)| (*old, *new)));
            let other = family(target, referenced, Some((other, new_other)));
            own == Some(false) || other == Some(false)
        })
    }
}

pub fn is_integer(name: &str) -> bool {
    matches!(name, "smallint" | "integer" | "bigint")
}

/// `varchar(10)` counts, `text[]` doesn't.
pub fn is_text(name: &str) -> bool {
    let base = name.split('(').next().unwrap_or(name);
    !name.ends_with(']') && matches!(base, "text" | "character varying" | "character")
}

fn column_fate(old: &Column, new: &Column, major: u32) -> Option<ColumnFate> {
    let retyped = canonical_type(&old.type_name) != canonical_type(&new.type_name)
        || old.collation != new.collation;
    let changed = |same_kind: bool| match retyped || !same_kind || major < 17 {
        true => Some(ColumnFate::Again),
        false => None,
    };
    // The server computes the values again if it can convert them by itself.
    let follows = || {
        let (from, to) = (
            canonical_type(&old.type_name),
            canonical_type(&new.type_name),
        );
        from != to && columns::follows(&from, &to)
    };
    match (&old.generated, &new.generated) {
        (Generated::Stored(a), Generated::Stored(b)) if a == b && retyped && follows() => {
            Some(ColumnFate::Retyped)
        }
        (Generated::Stored(a), Generated::Stored(b))
        | (Generated::Virtual(a), Generated::Virtual(b)) => match a == b && !retyped {
            true => None,
            false => changed(true),
        },
        (_, Generated::Stored(_) | Generated::Virtual(_)) => changed(false),
        (Generated::Virtual(_), _) => Some(ColumnFate::Again),
        _ if retyped => Some(ColumnFate::Retyped),
        _ => None,
    }
}

/// Whether the server can turn one into the other. For a table, that is only
/// not so for what makes it another kind of table.
fn can_change(old: &Node, new: &Node) -> bool {
    match (old, new) {
        (Node::Relation(_, old), Node::Relation(_, new)) => {
            if old.kind != new.kind {
                return false;
            }
            match old.kind {
                RelationKind::View => {
                    // Columns can only be added at the end. If somebody wrote
                    // the text, its columns aren't known.
                    let known = !new.columns.is_empty();
                    let same = |(a, b): (&Column, &Column)| {
                        (&a.name, &a.type_name, &a.collation)
                            == (&b.name, &b.type_name, &b.collation)
                    };
                    !known
                        || new.columns.len() >= old.columns.len()
                            && old.columns.iter().zip(&new.columns).all(same)
                }
                RelationKind::MaterializedView => {
                    query_text(old) == query_text(new) && old.access_method == new.access_method
                }
                RelationKind::PartitionedTable => old.partition_key == new.partition_key,
                RelationKind::ForeignTable => {
                    let server =
                        |relation: &Relation| relation.foreign.as_ref().map(|f| f.server.clone());
                    server(old) == server(new)
                }
                RelationKind::Table => true,
            }
        }
        (Node::Routine(_, old), Node::Routine(_, new)) => can_replace(old, new),
        (Node::Type(_, old), Node::Type(_, new)) => {
            if old.kind != new.kind {
                return false;
            }
            match old.kind {
                DataTypeKind::Enum => {
                    let mut labels = new.labels.iter();
                    old.labels
                        .iter()
                        .all(|label| labels.any(|other| other == label))
                }
                DataTypeKind::Domain => {
                    let base = |data_type: &DataType| {
                        let domain = data_type.domain.as_ref();
                        domain.map(|d| (canonical_type(&d.base_type), d.collation.clone()))
                    };
                    base(old) == base(new)
                }
                DataTypeKind::Composite => old.fields.iter().all(|field| {
                    let new = new.fields.iter().find(|other| other.name == field.name);
                    new.is_none_or(|new| {
                        canonical_type(&new.type_name) == canonical_type(&field.type_name)
                            && new.collation == field.collation
                    })
                }),
                DataTypeKind::Range | DataTypeKind::Base => old.parts == new.parts,
            }
        }
        (Node::Sequence(..), Node::Sequence(..)) => true,
        _ => false,
    }
}

pub fn query_text(relation: &Relation) -> String {
    super::super::relation::query(relation)
}

/// Whether `CREATE OR REPLACE` works.
fn can_replace(old: &Routine, new: &Routine) -> bool {
    if old.kind != new.kind || old.returns != new.returns {
        return false;
    }
    let same = old.definition == new.definition;
    if old.kind == RoutineKind::Aggregate {
        return same;
    }
    let header = |routine: &Routine| routine_header(routine.definition.as_deref()?);
    let (Some(old), Some(new)) = (header(old), header(new)) else {
        return true;
    };
    old.arguments.iter().zip(&new.arguments).all(|(old, new)| {
        // A name can be given, but not taken away or changed.
        (old.name.is_none() || old.name == new.name)
            && (old.default.is_none() || new.default.is_some())
    })
}

/// The SQL of the parts of a table that can get in the way of a change.
pub fn part_texts(name: &ObjectName, relation: &Relation) -> Vec<(Part, Mentions)> {
    let mut texts = Vec::new();
    let mut add = |kind, part: &str, mentions| {
        texts.push(((name.clone(), kind, part.to_owned()), mentions));
    };
    for constraint in relation.constraints.iter().filter(|c| !c.inherited) {
        let mentions = Mentions::of(&constraint.definition);
        add(PartKind::Constraint, &constraint.name, mentions);
    }
    let indexes = relation.indexes.iter();
    for index in indexes.filter(|i| !i.constraint && !i.inherited) {
        // Without the name of the index and that of the table.
        let definition = index.definition.split_once(" USING ");
        let definition = definition.map_or(index.definition.as_str(), |(_, rest)| rest);
        add(PartKind::Index, &index.name, Mentions::of(definition));
    }
    for trigger in relation.triggers.iter().filter(|t| !t.inherited) {
        let definition = trigger.definition.split_once(" TRIGGER ");
        let definition = definition.map_or(trigger.definition.as_str(), |(_, rest)| rest);
        let mut mentions = Mentions::of(definition);
        mentions.objects.remove(name);
        add(PartKind::Trigger, &trigger.name, mentions);
    }
    for policy in &relation.policies {
        let mut mentions = Mentions::default();
        for sql in policy.using.iter().chain(&policy.check) {
            mentions.add(sql);
        }
        add(PartKind::Policy, &policy.name, mentions);
    }
    for rule in &relation.rules {
        add(PartKind::Rule, &rule.name, Mentions::of(&rule.definition));
    }
    for statistics in &relation.statistics {
        let mentions = Mentions::of(&statistics.definition);
        add(PartKind::Statistics, &statistics.name.name, mentions);
    }
    texts
}
