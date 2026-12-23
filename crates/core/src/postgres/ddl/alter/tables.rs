//! Changes tables and views that stay, with everything that belongs to them.

use super::super::{
    Stage, id, name_of, parameters, parts as definitions, qualified, relation, relation_word,
};
use super::{
    Alter, Pairs,
    columns::{change_foreign_options, change_parameters},
    fates::{ColumnFate, query_text},
    parts::{PartKind, Parts},
};
use crate::{catalog::*, ddl::Warning};

/// Both versions of a table that stays.
pub struct Table<'a, 'f> {
    pub schema: &'a Schema,
    /// Its new name, as everywhere here.
    pub name: ObjectName,
    /// Such as `TABLE shop.orders`.
    pub target: String,
    pub old: &'f Relation,
    pub new: &'a Relation,
    pub parts: Parts<'f>,
    /// It leaves the table it belongs to, or joins another.
    pub moved: bool,
    pub has_children: bool,
    /// Its defaults and checks need something that needs the table.
    pub deferred: bool,
}

impl<'a, 'f> Table<'a, 'f> {
    /// The columns that are there before and after.
    pub fn columns(&self) -> Vec<(&'f Column, &'a Column)> {
        let new = self.new.columns.iter();
        new.filter_map(|new| Some((self.old.column(&new.name)?, new)))
            .collect()
    }

    /// Whether the column is changed here, and not by a parent.
    pub fn declares(&self, column: &Column) -> bool {
        (self.moved || !column.inherited) && self.new.of_type.is_none()
    }

    pub fn parent_column<'x>(&self, catalog: &'x Catalog, column: &str) -> Option<&'x Column> {
        let parents = self.new.inherits.iter();
        let mut parents = parents.chain(self.new.partition_of.iter().map(|p| &p.parent));
        parents.find_map(|parent| catalog.relation(parent)?.column(column))
    }

    /// The sequence of an identity column.
    pub fn identity<'x>(&self, catalog: &'x Catalog, column: &str) -> Option<&'x Sequence> {
        let schema = catalog.schema(&self.name.schema)?;
        schema.sequences.iter().find(|sequence| {
            let owner = sequence.owned_by.as_ref();
            sequence.identity
                && owner.is_some_and(|(table, owner)| *table == self.name && owner == column)
        })
    }
}

impl<'a, 'f> Alter<'a, 'f>
where
    'a: 'f,
{
    pub(super) fn change_relation(
        &mut self,
        schema: &'a Schema,
        old: &'f Relation,
        new: &'a Relation,
    ) {
        let name = name_of(schema, new);
        self.writer.object = ObjectRef::new(ObjectKind::Relation(new.kind), name.clone());
        let is_child = |relation: &Relation| {
            relation.inherits.contains(&name)
                || relation
                    .partition_of
                    .as_ref()
                    .is_some_and(|partition| partition.parent == name)
        };
        let moved = self.fates.moved.contains(&name);
        let remade = self.fates;
        let table = Table {
            schema,
            target: format!("{} {}", relation_word(new.kind), qualified(&name)),
            old,
            new,
            parts: Parts::new(old, new, moved, |kind, part| {
                remade.is_remade(&name, kind, part)
            }),
            moved,
            has_children: [self.from, self.to].iter().any(|catalog| {
                let schemas = catalog.schemas.iter();
                schemas.flat_map(|s| &s.relations).any(is_child)
            }),
            deferred: self.writer.deferred.contains(&name),
            name,
        };
        match new.kind {
            RelationKind::View => self.change_view(&table),
            RelationKind::MaterializedView => self.change_materialized_view(&table),
            _ => self.change_table(&table),
        }
        self.change_indexes(&table);
        self.change_reactions(&table);
        self.change_table_details(&table);
    }

    fn change_view(&mut self, table: &Table<'a, 'f>) {
        let (old, new, target) = (table.old, table.new, &table.target);
        let query = query_text(new);
        if let Some(text) = self.writer.texts.get(&self.writer.object).cloned() {
            self.writer.write(Stage::Create, text);
        } else if query_text(old) != query {
            let options = match new.options.is_empty() {
                true => String::new(),
                false => format!(" WITH ({})", parameters(&new.options)),
            };
            self.writer.write(
                Stage::Create,
                format!("CREATE OR REPLACE {target}{options} AS\n{query}"),
            );
        } else {
            for change in change_parameters(&old.options, &new.options) {
                self.writer
                    .write(Stage::Create, format!("ALTER {target} {change}"));
            }
        }
        for (old, new) in table.columns() {
            if old.default != new.default {
                let name = id(&new.name);
                let change = match &new.default {
                    Some(default) => format!("SET DEFAULT {default}"),
                    None => "DROP DEFAULT".to_owned(),
                };
                self.writer.write(
                    Stage::Complete,
                    format!("ALTER {target} ALTER COLUMN {name} {change}"),
                );
            }
        }
    }

    fn change_materialized_view(&mut self, table: &Table<'a, 'f>) {
        let (old, new, target) = (table.old, table.new, &table.target);
        for change in change_parameters(&old.options, &new.options) {
            self.clause(change);
        }
        self.change_tablespace(table);
        self.flush(Stage::Create, target);
        self.change_settings(table);
        if old.unpopulated != new.unpopulated {
            let data = if new.unpopulated { " WITH NO DATA" } else { "" };
            let name = qualified(&table.name);
            self.writer.write(
                Stage::Complete,
                format!("REFRESH MATERIALIZED VIEW {name}{data}"),
            );
        }
    }

    fn change_tablespace(&mut self, table: &Table<'a, 'f>) {
        let (old, new) = (table.old, table.new);
        if old.tablespace != new.tablespace {
            let tablespace = new.tablespace.as_deref().unwrap_or("pg_default");
            self.clause_with(
                format!("SET TABLESPACE {}", id(tablespace)),
                vec![Warning::Rewrites],
            );
        }
    }

    fn change_table(&mut self, table: &Table<'a, 'f>) {
        let (old, new) = (table.old, table.new);
        self.drop_columns(table);
        self.retype_columns(table);
        self.add_columns(table);
        self.change_columns(table);
        if old.of_type != new.of_type {
            self.clause(match &new.of_type {
                Some(of_type) => format!("OF {of_type}"),
                None => "NOT OF".to_owned(),
            });
        }
        for change in change_parameters(&old.options, &new.options) {
            self.clause(change);
        }
        if let (Some(old), Some(new)) = (&old.foreign, &new.foreign)
            && old.options != new.options
        {
            self.clause(change_foreign_options(&old.options, &new.options));
        }
        self.change_constraints(table);
        if old.row_security != new.row_security {
            let change = if new.row_security {
                "ENABLE"
            } else {
                "DISABLE"
            };
            self.clause(format!("{change} ROW LEVEL SECURITY"));
        }
        if old.force_row_security != new.force_row_security {
            let change = if new.force_row_security { "" } else { "NO " };
            self.clause(format!("{change}FORCE ROW LEVEL SECURITY"));
        }
        self.flush(Stage::Create, &table.target);
        // Each of these writes the table again by itself.
        if old.unlogged != new.unlogged {
            let word = if new.unlogged { "UNLOGGED" } else { "LOGGED" };
            self.clause_with(format!("SET {word}"), vec![Warning::Rewrites]);
            self.flush(Stage::Create, &table.target);
        }
        if old.access_method != new.access_method {
            let method = match &new.access_method {
                Some(method) => id(method),
                None if self.options.major >= 17 => "DEFAULT".to_owned(),
                None => "heap".to_owned(),
            };
            self.clause_with(
                format!("SET ACCESS METHOD {method}"),
                vec![Warning::Rewrites],
            );
            self.flush(Stage::Create, &table.target);
        }
        self.change_tablespace(table);
        self.flush(Stage::Create, &table.target);
        self.change_settings(table);
        if table.moved {
            self.join_parents(table);
        }
    }

    fn join_parents(&mut self, table: &Table<'a, 'f>) {
        let name = qualified(&table.name);
        let stays = |parent: &ObjectName| {
            !self
                .fates
                .is_removed(&(super::Class::Relation, parent.clone(), String::new()))
        };
        let new: Vec<_> = table
            .new
            .inherits
            .iter()
            .filter(|parent| !(table.old.inherits.contains(parent) && stays(parent)))
            .collect();
        for parent in new {
            let parent = qualified(parent);
            self.writer.write(
                Stage::Complete,
                format!("ALTER TABLE {name} INHERIT {parent}"),
            );
        }
        if let Some(partition) = &table.new.partition_of {
            let (parent, bound) = (qualified(&partition.parent), &partition.bound);
            let warnings = vec![
                Warning::Scans,
                Warning::MayFail("Fails if the table has rows that belong elsewhere.".into()),
            ];
            self.writer.write_with(
                Stage::Complete,
                format!("ALTER TABLE {parent} ATTACH PARTITION {name} {bound}"),
                warnings,
            );
        }
    }

    fn change_constraints(&mut self, table: &Table<'a, 'f>) {
        for (old, new) in &table.parts.constraints.kept {
            self.rename_constraint(table, &old.name, &new.name);
            if !old.validated && new.validated {
                self.validate(table, &new.name);
            }
        }
        for constraint in &table.parts.constraints.new {
            let name = &constraint.name;
            let definition = definition_of(constraint);
            // The name can be left to the server.
            let line = match name.is_empty() {
                true => format!("ADD {definition}"),
                false => format!("ADD CONSTRAINT {} {definition}", id(name)),
            };
            let is_same = |old: &Constraint| {
                old.kind == constraint.kind && old.definition == constraint.definition
            };
            let is_known = table.old.constraints.iter().any(is_same);
            let mut warnings = Vec::new();
            if constraint.validated {
                warnings.push(Warning::Scans);
            }
            if constraint.validated && (!is_known || self.is_retyped(table, &constraint.columns)) {
                warnings.push(Warning::MayFail(match constraint.kind {
                    ConstraintKind::PrimaryKey => format!(
                        "Fails if rows have the same {0}, or none.",
                        constraint.columns.join(", ")
                    ),
                    ConstraintKind::Unique => format!(
                        "Fails if rows have the same {}.",
                        constraint.columns.join(", ")
                    ),
                    ConstraintKind::Check | ConstraintKind::Exclusion => {
                        "Fails if there are rows that break the rule.".to_owned()
                    }
                }));
            }
            match table.deferred && constraint.kind == ConstraintKind::Check {
                true => self.writer.write_with(
                    Stage::Complete,
                    format!("ALTER {} {line}", table.target),
                    warnings,
                ),
                false => self.clause_with(line, warnings),
            }
        }
        for (old, new) in &table.parts.foreign_keys.kept {
            self.rename_constraint(table, &old.name, &new.name);
            if (old.deferrable, old.initially_deferred) != (new.deferrable, new.initially_deferred)
            {
                let how = match (new.deferrable, new.initially_deferred) {
                    (_, true) => "DEFERRABLE INITIALLY DEFERRED",
                    (true, false) => "DEFERRABLE INITIALLY IMMEDIATE",
                    (false, false) => "NOT DEFERRABLE",
                };
                self.clause(format!("ALTER CONSTRAINT {} {how}", id(&new.name)));
            }
            if !old.validated && new.validated {
                self.validate(table, &new.name);
            }
        }
        for key in &table.parts.foreign_keys.new {
            let definition = match key.definition.is_empty() {
                true => definitions::foreign_key(key),
                false => key.definition.clone(),
            };
            let line = match key.name.is_empty() {
                true => format!("ADD {definition}"),
                false => format!("ADD CONSTRAINT {} {definition}", id(&key.name)),
            };
            let mut warnings = Vec::new();
            if key.validated {
                warnings.push(Warning::BlocksWrites);
                let is_known = table
                    .old
                    .foreign_keys
                    .iter()
                    .any(|old| old.definition == key.definition);
                if !is_known || self.is_retyped(table, &key.columns) {
                    warnings.push(Warning::MayFail(format!(
                        "Fails if there are rows whose {} isn't in {}.",
                        key.columns.join(", "),
                        key.references.name
                    )));
                }
            }
            let target = &table.target;
            self.writer.write_with(
                Stage::ForeignKeys,
                format!("ALTER {target} {line}"),
                warnings,
            );
        }
    }

    fn is_retyped(&self, table: &Table, columns: &[String]) -> bool {
        columns
            .iter()
            .any(|column| self.fates.column(&table.name, column).is_some())
    }

    fn validate(&mut self, table: &Table<'a, 'f>, name: &str) {
        let warnings = vec![Warning::MayFail(
            "Fails if there are rows that break the rule.".into(),
        )];
        self.writer.write_with(
            Stage::Reactions,
            format!("ALTER {} VALIDATE CONSTRAINT {}", table.target, id(name)),
            warnings,
        );
    }

    fn rename_constraint(&mut self, table: &Table<'a, 'f>, old: &str, new: &str) {
        if old != new {
            let (target, old, new) = (&table.target, id(old), id(new));
            self.writer.write(
                Stage::Rename,
                format!("ALTER {target} RENAME CONSTRAINT {old} TO {new}"),
            );
        }
    }

    fn change_indexes(&mut self, table: &Table<'a, 'f>) {
        let schema = &table.name.schema;
        let full = |name: &str| qualified(&ObjectName::new(schema.clone(), name));
        let is_partitioned = table.new.kind == RelationKind::PartitionedTable;
        let mut settled: Vec<(Option<&Index>, &Index)> = Vec::new();
        for (old, new) in &table.parts.indexes.kept {
            if old.name != new.name {
                self.writer.write(
                    Stage::Rename,
                    format!(
                        "ALTER INDEX {} RENAME TO {}",
                        full(&old.name),
                        id(&new.name)
                    ),
                );
            }
            settled.push((Some(old), new));
        }
        let by_name = |relation: &'f Relation, name: &str| {
            let mut indexes = relation.indexes.iter();
            indexes.find(|index| index.constraint && index.name == name)
        };
        for (old, new) in &table.parts.constraints.kept {
            if let (Some(old), Some(new)) =
                (by_name(table.old, &old.name), by_name(table.new, &new.name))
            {
                settled.push((Some(old), new));
            }
        }
        for new in &table.parts.constraints.new {
            settled.extend(by_name(table.new, &new.name).map(|new| (None, new)));
        }
        for index in &table.parts.indexes.new {
            let mut definition = match index.definition.is_empty() {
                true => definitions::index(&table.name, index),
                false => index.definition.clone(),
            };
            let mut warnings = Vec::new();
            let concurrently = self.options.concurrently && !is_partitioned;
            if !concurrently {
                warnings.push(Warning::BlocksWrites);
            }
            let is_known = table
                .old
                .indexes
                .iter()
                .any(|old| old.definition == index.definition);
            if index.unique && !is_known {
                warnings.push(Warning::MayFail(
                    "Fails if rows have the same values.".into(),
                ));
            }
            match concurrently {
                true => {
                    definition = definition.replacen(" INDEX ", " INDEX CONCURRENTLY ", 1);
                    self.writer
                        .write_with(Stage::Concurrent, definition, warnings);
                    if let Some((_, step)) = self.writer.steps.last_mut() {
                        step.alone = true;
                    }
                }
                false => self.writer.write_with(Stage::Indexes, definition, warnings),
            }
            let target = format!("INDEX {}", full(&index.name));
            let stage = if concurrently {
                Stage::Concurrent
            } else {
                Stage::Comments
            };
            self.writer
                .comment(stage, &target, index.comment.as_deref());
            if index.clustered {
                let name = id(&index.name);
                let target = &table.target;
                self.writer.write(
                    Stage::AfterIndexes,
                    format!("ALTER {target} CLUSTER ON {name}"),
                );
            }
        }
        for (old, new) in settled {
            let empty = Index::default();
            let before = old.unwrap_or(&empty);
            let name = full(&new.name);
            for change in change_parameters(&before.options, &new.options) {
                self.writer
                    .write(Stage::AfterIndexes, format!("ALTER INDEX {name} {change}"));
            }
            if before.tablespace != new.tablespace {
                let tablespace = id(new.tablespace.as_deref().unwrap_or("pg_default"));
                self.writer.write(
                    Stage::AfterIndexes,
                    format!("ALTER INDEX {name} SET TABLESPACE {tablespace}"),
                );
            }
            self.change_comment(&format!("INDEX {name}"), &before.comment, &new.comment);
            if new.clustered && !before.clustered {
                let index = id(&new.name);
                let target = &table.target;
                self.writer.write(
                    Stage::AfterIndexes,
                    format!("ALTER {target} CLUSTER ON {index}"),
                );
            }
        }
        // An index that goes takes this along.
        let clustered = |relation: &Relation| {
            let mut indexes = relation.indexes.iter();
            indexes.any(|index| index.clustered)
        };
        let lost = table.parts.indexes.gone.iter().any(|index| index.clustered);
        if clustered(table.old) && !clustered(table.new) && !lost {
            self.writer.write(
                Stage::AfterIndexes,
                format!("ALTER {} SET WITHOUT CLUSTER", table.target),
            );
        }
        self.change_replica_identity(table);
    }

    fn change_replica_identity(&mut self, table: &Table<'a, 'f>) {
        let (old, new) = (&table.old.replica_identity, &table.new.replica_identity);
        // An index that was made again isn't the same to the server.
        let same = match (old, new) {
            (ReplicaIdentity::Index(old), ReplicaIdentity::Index(new)) => {
                let indexes = &table.parts.indexes.kept;
                let keys = &table.parts.constraints.kept;
                indexes
                    .iter()
                    .any(|(a, b)| a.name == *old && b.name == *new)
                    || keys.iter().any(|(a, b)| a.name == *old && b.name == *new)
            }
            _ => old == new,
        };
        if same {
            return;
        }
        let identity = match new {
            ReplicaIdentity::Default => "DEFAULT".to_owned(),
            ReplicaIdentity::Nothing => "NOTHING".to_owned(),
            ReplicaIdentity::Full => "FULL".to_owned(),
            ReplicaIdentity::Index(index) => format!("USING INDEX {}", id(index)),
        };
        let name = qualified(&table.name);
        self.writer.write(
            Stage::AfterIndexes,
            format!("ALTER TABLE ONLY {name} REPLICA IDENTITY {identity}"),
        );
    }

    fn change_reactions(&mut self, table: &Table<'a, 'f>) {
        let name = qualified(&table.name);
        for (old, new) in &table.parts.triggers.kept {
            if old.name != new.name {
                let (old, new) = (id(&old.name), id(&new.name));
                self.writer.write(
                    Stage::Rename,
                    format!("ALTER TRIGGER {old} ON {name} RENAME TO {new}"),
                );
            }
            if old.mode != new.mode {
                self.change_firing(&name, new.mode, "TRIGGER", &new.name);
            }
        }
        for new in table
            .new
            .triggers
            .iter()
            .filter(|t| t.inherited && !table.moved)
        {
            let parent = |catalog: &Catalog| {
                let partition = table.new.partition_of.as_ref()?;
                let parent = catalog.relation(&partition.parent)?;
                let trigger = parent.triggers.iter().find(|t| t.name == new.name)?;
                Some(trigger.mode)
            };
            let old = table.old.triggers.iter().find(|t| t.name == new.name);
            let (was, is) = (parent(self.from), parent(self.to));
            let mode = match old {
                Some(old) if was == is => old.mode,
                _ => is.unwrap_or_default(),
            };
            if mode != new.mode {
                self.change_firing(&name, new.mode, "TRIGGER", &new.name);
            }
        }
        for trigger in in_order(&table.new.triggers, &table.parts.triggers) {
            self.writer.trigger(table.new, trigger, &name);
        }
        for (old, new) in &table.parts.rules.kept {
            if old.name != new.name {
                let (old, new) = (id(&old.name), id(&new.name));
                self.writer.write(
                    Stage::Rename,
                    format!("ALTER RULE {old} ON {name} RENAME TO {new}"),
                );
            }
            if old.mode != new.mode {
                self.change_firing(&name, new.mode, "RULE", &new.name);
            }
        }
        for rule in in_order(&table.new.rules, &table.parts.rules) {
            self.writer.rule(rule, &name);
        }
        for (old, new) in &table.parts.policies.kept {
            self.change_policy(&name, old, new);
        }
        for policy in in_order(&table.new.policies, &table.parts.policies) {
            self.writer.policy(policy, &name);
        }
        for (old, new) in &table.parts.statistics.kept {
            if old.name.name != new.name.name {
                let (old, new) = (qualified(&old.name), id(&new.name.name));
                self.writer.write(
                    Stage::Rename,
                    format!("ALTER STATISTICS {old} RENAME TO {new}"),
                );
            }
        }
        for statistics in &table.parts.statistics.new {
            self.writer
                .write(Stage::Reactions, statistics.definition.clone());
            let target = format!("STATISTICS {}", qualified(&statistics.name));
            let comment = statistics.comment.as_deref();
            self.writer.comment(Stage::Comments, &target, comment);
        }
    }

    fn change_firing(&mut self, table: &str, mode: Firing, word: &str, name: &str) {
        let (change, name) = (relation::firing(mode), id(name));
        self.writer.write(
            Stage::Reactions,
            format!("ALTER TABLE {table} {change} {word} {name}"),
        );
    }

    fn change_policy(&mut self, table: &str, old: &Policy, new: &Policy) {
        if old.name != new.name {
            let (old, new) = (id(&old.name), id(&new.name));
            self.writer.write(
                Stage::Rename,
                format!("ALTER POLICY {old} ON {table} RENAME TO {new}"),
            );
        }
        let mut changes = String::new();
        if old.roles != new.roles {
            changes += &format!(" TO {}", super::super::ids(&new.roles));
        }
        if let Some(using) = new.using.as_ref().filter(|_| old.using != new.using) {
            changes += &format!("\n    USING {}", super::super::wrapped(using));
        }
        if let Some(check) = new.check.as_ref().filter(|_| old.check != new.check) {
            changes += &format!("\n    WITH CHECK {}", super::super::wrapped(check));
        }
        if !changes.is_empty() {
            let name = id(&new.name);
            self.writer.write(
                Stage::Reactions,
                format!("ALTER POLICY {name} ON {table}{changes}"),
            );
        }
    }

    /// Owner, rights, and comments.
    fn change_table_details(&mut self, table: &Table<'a, 'f>) {
        let (old, new, target) = (table.old, table.new, &table.target);
        let name = qualified(&table.name);
        self.change_owner(target, &old.owner, &new.owner);
        let on = format!("TABLE {name}");
        self.change_privileges(&on, "", &old.privileges, &new.privileges);
        self.change_comment(target, &old.comment, &new.comment);
        for column in &new.columns {
            let empty = Column::default();
            let old = match self.is_fresh(table, column) {
                true => &empty,
                false => old.column(&column.name).unwrap_or(&empty),
            };
            let columns = format!(" ({})", id(&column.name));
            self.change_privileges(&on, &columns, &old.privileges, &column.privileges);
            let target = format!("COLUMN {name}.{}", id(&column.name));
            self.change_comment(&target, &old.comment, &column.comment);
        }
        let constraint = |part: &str| format!("CONSTRAINT {} ON {name}", id(part));
        let parts = &table.parts;
        let mut comments: Vec<(String, Option<String>, Option<String>)> = Vec::new();
        for (old, new) in &parts.constraints.kept {
            comments.push((
                constraint(&new.name),
                old.comment.clone(),
                new.comment.clone(),
            ));
        }
        for new in &parts.constraints.new {
            comments.push((constraint(&new.name), None, new.comment.clone()));
        }
        for (old, new) in &parts.foreign_keys.kept {
            comments.push((
                constraint(&new.name),
                old.comment.clone(),
                new.comment.clone(),
            ));
        }
        for new in &parts.foreign_keys.new {
            comments.push((constraint(&new.name), None, new.comment.clone()));
        }
        for (old, new) in &parts.triggers.kept {
            let target = format!("TRIGGER {} ON {name}", id(&new.name));
            comments.push((target, old.comment.clone(), new.comment.clone()));
        }
        for (old, new) in &parts.rules.kept {
            let target = format!("RULE {} ON {name}", id(&new.name));
            comments.push((target, old.comment.clone(), new.comment.clone()));
        }
        for (old, new) in &parts.policies.kept {
            let target = format!("POLICY {} ON {name}", id(&new.name));
            comments.push((target, old.comment.clone(), new.comment.clone()));
        }
        for (old, new) in &parts.statistics.kept {
            let target = format!("STATISTICS {}", qualified(&new.name));
            comments.push((target, old.comment.clone(), new.comment.clone()));
        }
        for (target, old, new) in comments {
            self.change_comment(&target, &old, &new);
        }
    }

    /// Drops the parts of a table that have to go first, under its old name.
    /// Keys go in a second round, when no view needs them anymore.
    pub(super) fn drop_parts(
        &mut self,
        table: &ObjectRef,
        name: &ObjectName,
        old: &'f Relation,
        new: &'a Relation,
        keys: bool,
    ) {
        let fates = self.fates;
        let parts = Parts::new(old, new, fates.moved.contains(name), |kind, part| {
            fates.is_remade(name, kind, part)
        });
        self.writer.object = table.clone();
        let target = format!("{} {}", relation_word(old.kind), qualified(&table.name));
        let on = qualified(&table.name);
        // The server drops it together with the column.
        let goes_along = |kind: PartKind, part: &str, columns: Vec<&String>| {
            !fates.is_remade(name, kind, part)
                && columns
                    .into_iter()
                    .any(|column| fates.column(name, column) == Some(ColumnFate::Gone))
        };
        let is_key = |constraint: &Constraint| {
            matches!(
                constraint.kind,
                ConstraintKind::PrimaryKey | ConstraintKind::Unique
            )
        };
        if !keys {
            for key in &parts.foreign_keys.gone {
                if !goes_along(
                    PartKind::ForeignKey,
                    &key.name,
                    key.columns.iter().collect(),
                ) {
                    self.clause(format!("DROP CONSTRAINT {}", id(&key.name)));
                }
            }
            for (word, names) in [
                ("POLICY", names(&parts.policies, |p| &p.name)),
                ("TRIGGER", names(&parts.triggers, |p| &p.name)),
                ("RULE", names(&parts.rules, |p| &p.name)),
            ] {
                for part in names {
                    self.writer
                        .write(Stage::Drop, format!("DROP {word} {} ON {on}", id(&part)));
                }
            }
            for statistics in &parts.statistics.gone {
                let known = self.before.relation(&table.name);
                let known = known.and_then(|relation| {
                    let mut all = relation.statistics.iter();
                    all.find(|other| other.name.name == statistics.name.name)
                });
                let name = known.map_or(&statistics.name, |known| &known.name);
                self.writer
                    .write(Stage::Drop, format!("DROP STATISTICS {}", qualified(name)));
            }
        }
        for constraint in parts.constraints.gone.iter().filter(|c| is_key(c) == keys) {
            let columns = constraint.columns.iter().collect();
            if !goes_along(PartKind::Constraint, &constraint.name, columns) {
                self.clause(format!("DROP CONSTRAINT {}", id(&constraint.name)));
            }
        }
        if !keys {
            for index in &parts.indexes.gone {
                let columns = index.columns.iter().flatten().chain(&index.included);
                if goes_along(PartKind::Index, &index.name, columns.collect()) {
                    continue;
                }
                let taken = new.indexes.iter().any(|other| other.name == index.name);
                let concurrently = self.options.concurrently
                    && !taken
                    && !fates.is_remade(name, PartKind::Index, &index.name)
                    && old.kind != RelationKind::PartitionedTable;
                match concurrently {
                    true => {
                        let index = ObjectName::new(name.schema.clone(), index.name.clone());
                        let sql = format!("DROP INDEX CONCURRENTLY {}", qualified(&index));
                        self.writer.write(Stage::Concurrent, sql);
                        if let Some((_, step)) = self.writer.steps.last_mut() {
                            step.alone = true;
                        }
                    }
                    false => {
                        let schema = table.name.schema.clone();
                        let index = ObjectName::new(schema, index.name.clone());
                        self.writer
                            .write(Stage::Drop, format!("DROP INDEX {}", qualified(&index)));
                    }
                }
            }
        }
        for column in old
            .columns
            .iter()
            .filter(|column| !column.inherited || !keys)
        {
            let old_name = id(&self.old_column(name, &column.name));
            let at = (name.clone(), column.name.clone());
            let early = fates.is_dropped_early(name, &column.name) && !column.inherited;
            // Views can use it, but it must not need a function that goes.
            let is_bound = matches!(&column.generated,
                Generated::Stored(sql) if fates.touches(sql));
            if early && keys {
                // It comes back with the same values.
                let returns = fates.columns.get(&at) == Some(&ColumnFate::Again)
                    && !matches!(
                        column.generated,
                        Generated::No | Generated::IdentityAlways | Generated::IdentityByDefault
                    );
                let warnings = match returns {
                    true => Vec::new(),
                    false => super::columns::losing(column),
                };
                self.clause_with(format!("DROP COLUMN {old_name}"), warnings);
            } else if !keys && (fates.defaults.contains(&at) || early && is_bound) {
                let what = match column.generated {
                    Generated::Stored(_) => "EXPRESSION",
                    Generated::IdentityAlways | Generated::IdentityByDefault => "IDENTITY",
                    _ => "DEFAULT",
                };
                self.clause(format!("ALTER COLUMN {old_name} DROP {what}"));
            }
        }
        self.flush(Stage::Drop, &target);
    }
}

fn names<T>(pairs: &Pairs<T>, name: impl Fn(&T) -> &String) -> Vec<String> {
    pairs.gone.iter().map(|part| name(part).clone()).collect()
}

/// The new ones, by reference to the new table.
fn in_order<'a, T>(all: &'a [T], pairs: &Pairs<T>) -> Vec<&'a T> {
    let is_new = |part: &&T| pairs.new.iter().any(|new| std::ptr::eq(*new, *part));
    all.iter().filter(is_new).collect()
}

fn definition_of(constraint: &Constraint) -> String {
    match constraint.definition.is_empty() {
        true => definitions::constraint(constraint),
        false => constraint.definition.clone(),
    }
}
