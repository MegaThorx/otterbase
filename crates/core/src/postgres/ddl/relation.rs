//! Tables, views, and everything that belongs to them.

use super::{
    Stage, Writer, foreign_options, id, ids, literal, name_of, names, objects, parameters,
    qualified, relation_word, wrapped,
};
use crate::{
    Dialect as _,
    catalog::*,
    dialect::{TokenKind, tokens},
    postgres::PostgresDialect,
};

/// `name type`, the collation, and the constraints of the column itself.
/// `sequence` counts for an identity column.
pub(super) fn column(column: &Column, sequence: Option<(&ObjectName, &Sequence)>) -> String {
    let mut sql = format!("{} {}", id(&column.name), column.type_name);
    if let Some(collation) = &column.collation {
        sql += &format!(" COLLATE {collation}");
    }
    sql += &foreign_options(&column.foreign_options);
    let identity = |word: &str| format!(" {}", identity(word, &column.name, sequence));
    match &column.generated {
        Generated::IdentityAlways => sql += &identity("ALWAYS"),
        Generated::IdentityByDefault => sql += &identity("BY DEFAULT"),
        Generated::Stored(expression) => {
            sql += &format!(" GENERATED ALWAYS AS {} STORED", wrapped(expression));
        }
        Generated::Virtual(expression) => {
            sql += &format!(" GENERATED ALWAYS AS {} VIRTUAL", wrapped(expression));
        }
        Generated::No => {
            if let Some(default) = &column.default {
                sql += &format!(" DEFAULT {default}");
            }
        }
    }
    sql + &not_null(column, sequence.map_or("", |(table, _)| &table.name))
}

/// A column as its table declares it. Its default says `serial` already if it
/// can.
pub(super) fn own_column(
    column: &Column,
    sequence: Option<(&ObjectName, &Sequence)>,
    table: &str,
) -> String {
    let Some(sequence) = sequence else {
        let not_null = not_null(column, table);
        let bare = Column {
            nullable: true,
            ..column.clone()
        };
        return self::column(&bare, None) + &not_null;
    };
    let mut line = self::column(column, Some(sequence));
    // Identity columns can't be null anyway.
    if line.ends_with(") NOT NULL") || line.ends_with("IDENTITY NOT NULL") {
        line.truncate(line.len() - " NOT NULL".len());
    }
    line
}

/// `GENERATED … AS IDENTITY`, where `word` is `ALWAYS` or `BY DEFAULT`.
pub(super) fn identity(
    word: &str,
    column: &str,
    sequence: Option<(&ObjectName, &Sequence)>,
) -> String {
    let options = sequence.map(|(table, sequence)| {
        let mut options = Vec::new();
        let usual = names::automatic(&table.name, column, "seq");
        // A new one gets its name from the server.
        if !sequence.name.is_empty() && sequence.name != usual {
            let name = ObjectName::new(table.schema.clone(), sequence.name.clone());
            options.push(format!("SEQUENCE NAME {}", qualified(&name)));
        }
        options.extend(objects::sequence_options(sequence));
        options.join(" ")
    });
    let options = options.filter(|options| !options.is_empty());
    let options = options.map_or_else(String::new, |options| format!(" ({options})"));
    format!("GENERATED {word} AS IDENTITY{options}")
}

/// ` NOT NULL`, with a name if somebody chose one.
pub(super) fn not_null(column: &Column, table: &str) -> String {
    let rule = column.not_null.as_ref();
    if column.nullable || rule.is_some_and(|rule| rule.not_validated) {
        return String::new();
    }
    let Some(rule) = rule.filter(|_| !table.is_empty()) else {
        return " NOT NULL".to_owned();
    };
    let mut sql = match rule.name == names::automatic(table, &column.name, "not_null") {
        true => " NOT NULL".to_owned(),
        false => format!(" CONSTRAINT {} NOT NULL", id(&rule.name)),
    };
    if rule.no_inherit {
        sql += " NO INHERIT";
    }
    sql
}

fn is_key(constraint: &Constraint) -> bool {
    constraint.kind != ConstraintKind::Check
}

/// How a table gets its columns.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// It lists all of them.
    Own,
    /// From the table it is a partition of, or from a type.
    Taken,
    /// From its parents, with more of its own.
    Inherited,
}

impl<'a> Writer<'a> {
    pub(super) fn single_relation(&mut self, schema: &'a Schema, relation: &'a Relation) {
        self.single = true;
        let mut family = vec![(schema, relation)];
        let mut next = 0;
        while let Some((_, parent)) = family.get(next).copied() {
            next += 1;
            if parent.kind == RelationKind::PartitionedTable {
                // They can be in any schema.
                let schemas = self.catalog.schemas.iter().filter(|schema| schema.loaded);
                let name = name_of(family[next - 1].0, parent);
                for schema in schemas {
                    let partitions = schema.relations.iter().filter(|other| {
                        let of = other.partition_of.as_ref();
                        of.is_some_and(|partition| partition.parent == name)
                    });
                    family.extend(partitions.map(|partition| (&**schema, partition)));
                }
            }
        }
        for (schema, relation) in &family {
            let sequences = self.owned_sequences(schema, relation);
            for sequence in &sequences {
                self.sequence(schema, sequence);
            }
            self.relation(schema, relation);
            for sequence in sequences {
                self.sequence_owner(schema, sequence);
            }
        }
        self.all_indexes(family);
    }

    fn owned_sequences(&self, schema: &'a Schema, relation: &Relation) -> Vec<&'a Sequence> {
        let sequences = schema.sequences.iter().filter(|sequence| {
            let owner = sequence.owned_by.as_ref();
            !sequence.identity
                && owner.is_some_and(|(table, _)| {
                    table.name == relation.name && table.schema == schema.name
                })
        });
        sequences.collect()
    }

    pub(super) fn relation(&mut self, schema: &'a Schema, relation: &'a Relation) {
        let name = name_of(schema, relation);
        self.object = ObjectRef::new(ObjectKind::Relation(relation.kind), name.clone());
        self.find_names_to_keep(&name, relation);
        let target = format!("{} {}", relation_word(relation.kind), qualified(&name));
        match relation.kind {
            RelationKind::View => self.view(relation, &target),
            RelationKind::MaterializedView => self.materialized_view(relation, &target),
            _ => self.table(schema, relation, &name),
        }
        self.owner(Stage::Create, &target, &relation.owner);
        let table = format!("TABLE {}", qualified(&name));
        self.privileges(Stage::Create, &table, &relation.privileges);
        for column in &relation.columns {
            let columns = format!(" ({})", id(&column.name));
            self.column_privileges(Stage::Create, &table, &columns, &column.privileges);
        }
        self.comment(Stage::Comments, &target, relation.comment.as_deref());
        for column in &relation.columns {
            let target = format!("COLUMN {}.{}", qualified(&name), id(&column.name));
            self.comment(Stage::Comments, &target, column.comment.as_deref());
        }
        self.reactions(relation, &name);
    }

    fn view(&mut self, relation: &Relation, target: &str) {
        let query = query(relation);
        let options = match relation.options.is_empty() {
            true => String::new(),
            false => format!(" WITH ({})", parameters(&relation.options)),
        };
        self.create_object(
            Stage::Create,
            format!("CREATE {target}{options} AS\n{query}"),
        );
        for column in &relation.columns {
            if let Some(default) = &column.default {
                let column = id(&column.name);
                self.write(
                    Stage::Complete,
                    format!("ALTER {target} ALTER COLUMN {column} SET DEFAULT {default}"),
                );
            }
        }
    }

    fn materialized_view(&mut self, relation: &Relation, target: &str) {
        let query = query(relation);
        let data = match relation.unpopulated {
            true => "WITH NO DATA",
            false => "WITH DATA",
        };
        let storage = storage(relation);
        self.create_object(
            Stage::Create,
            format!("CREATE {target}{storage} AS\n{query}\n{data}"),
        );
        self.column_settings(relation, target);
    }

    fn table(&mut self, schema: &'a Schema, relation: &'a Relation, name: &ObjectName) {
        let deferred = self.deferred.contains(name);
        let parents = self.parents(relation);
        let shape = shape(relation, &parents);
        let partition = relation.partition_of.as_ref();
        let sequences = schema.sequences.iter().filter(|s| s.identity);
        let sequences: Vec<_> = sequences
            .filter_map(|s| Some((&s.owned_by.as_ref()?.1, &s.owned_by.as_ref()?.0, s)))
            .filter(|(_, table, _)| *table == name)
            .collect();

        let mut lines = Vec::new();
        for column in &relation.columns {
            let mut column = column.clone();
            if let Some(serial) = self.serial(schema, relation, &column) {
                column.type_name = serial.to_owned();
                column.default = None;
            }
            if deferred && column.generated == Generated::No {
                column.default = None;
            }
            let parent = parent_column(&parents, &column.name);
            match shape {
                Shape::Own => {}
                Shape::Inherited if !column.inherited => {}
                // Its differences follow in statements of their own.
                Shape::Inherited => continue,
                Shape::Taken => {
                    lines.extend(override_column(&column, parent, &relation.name));
                    continue;
                }
            }
            let sequence = sequences.iter().find(|(owner, ..)| **owner == column.name);
            let sequence = sequence.map(|(_, table, sequence)| (*table, *sequence));
            lines.push(own_column(&column, sequence, &relation.name));
        }

        let by_hand = self.by_hand.contains(name);
        let mut later = Vec::new();
        let mut keys: Vec<_> = relation.constraints.iter().collect();
        keys.sort_by_key(|constraint| match constraint.kind {
            ConstraintKind::PrimaryKey => 0,
            ConstraintKind::Unique => 1,
            ConstraintKind::Exclusion => 2,
            ConstraintKind::Check => 3,
        });
        for constraint in keys {
            if constraint.inherited && shape != Shape::Own || by_hand && is_key(constraint) {
                continue;
            }
            let line = named(&constraint.name, &constraint.definition);
            // `CREATE TABLE` would count a constraint as checked.
            match !constraint.validated || deferred && !is_key(constraint) {
                true => later.push((Stage::Complete, line)),
                false => lines.push(line),
            }
        }
        for key in relation.foreign_keys.iter().filter(|key| !key.inherited) {
            let line = named(&key.name, &key.definition);
            match (self.single || self.inline_keys.contains(name)) && key.validated {
                true => lines.push(line),
                false => later.push((Stage::ForeignKeys, line)),
            }
        }

        let table = qualified(name);
        let mut sql = "CREATE ".to_owned();
        if relation.unlogged {
            sql += "UNLOGGED ";
        }
        sql += &format!(
            "{} {table}",
            relation_word(match relation.kind {
                RelationKind::ForeignTable => RelationKind::ForeignTable,
                _ => RelationKind::Table,
            })
        );
        match (shape, partition, &relation.of_type) {
            (Shape::Taken, Some(partition), _) => {
                sql += &format!(" PARTITION OF {}", qualified(&partition.parent));
            }
            (Shape::Taken, None, Some(of_type)) => sql += &format!(" OF {of_type}"),
            _ => {}
        }
        if !lines.is_empty() || shape != Shape::Taken {
            sql += &match lines.is_empty() {
                true => " ()".to_owned(),
                false => format!(" (\n    {}\n)", lines.join(",\n    ")),
            };
        }
        if let (Shape::Taken, Some(partition)) = (shape, partition) {
            // On a line of its own after a list, as the rest is.
            let space = if lines.is_empty() { "\n    " } else { " " };
            sql += &format!("{space}{}", partition.bound);
        }
        if shape == Shape::Inherited {
            let parents: Vec<_> = relation.inherits.iter().map(qualified).collect();
            sql += &format!(" INHERITS ({})", parents.join(", "));
        }
        if let Some(key) = &relation.partition_key {
            sql += &format!(" PARTITION BY {key}");
        }
        sql += &storage(relation);
        if let Some(foreign) = &relation.foreign {
            sql += &format!(" SERVER {}", id(&foreign.server));
            sql += &foreign_options(&foreign.options);
        }
        self.write(Stage::Create, sql);

        if shape == Shape::Inherited {
            self.inherited_differences(relation, &parents, &table);
        }
        if shape == Shape::Taken {
            for column in &relation.columns {
                let parent = parent_column(&parents, &column.name);
                if parent.is_some_and(|parent| {
                    parent.generated == Generated::No && parent.default.is_some()
                }) && column.default.is_none()
                {
                    let column = id(&column.name);
                    self.write(
                        Stage::Create,
                        format!("ALTER TABLE ONLY {table} ALTER COLUMN {column} DROP DEFAULT"),
                    );
                }
            }
        }
        if shape == Shape::Own {
            for parent in &relation.inherits {
                let parent = qualified(parent);
                self.write(
                    Stage::Create,
                    format!("ALTER TABLE {table} INHERIT {parent}"),
                );
            }
            if let Some(partition) = partition {
                let parent = qualified(&partition.parent);
                let bound = &partition.bound;
                self.write(
                    Stage::Create,
                    format!("ALTER TABLE {parent} ATTACH PARTITION {table} {bound}"),
                );
            }
        }
        if deferred {
            for column in &relation.columns {
                let parent = parent_column(&parents, &column.name);
                let known = parent.is_some_and(|parent| parent.default == column.default);
                if let (false, Generated::No, Some(default)) =
                    (known, &column.generated, &column.default)
                {
                    let column = id(&column.name);
                    self.write(
                        Stage::Complete,
                        format!(
                            "ALTER TABLE ONLY {table} ALTER COLUMN {column} SET DEFAULT {default}"
                        ),
                    );
                }
            }
        }
        for (stage, line) in later {
            self.write(stage, format!("ALTER TABLE {table} ADD {line}"));
        }
        for column in &relation.columns {
            if let Some(rule) = column.not_null.as_ref().filter(|rule| rule.not_validated) {
                let (rule, column) = (id(&rule.name), id(&column.name));
                self.write(
                    Stage::Complete,
                    format!(
                        "ALTER TABLE {table} ADD CONSTRAINT {rule} NOT NULL {column} NOT VALID"
                    ),
                );
            }
        }
        for (_, _, sequence) in &sequences {
            self.identity_sequence(schema, relation, sequence);
        }
        self.column_settings(
            relation,
            &format!("{} ONLY {table}", relation_word(relation.kind)),
        );
        if relation.row_security {
            self.write(
                Stage::Create,
                format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY"),
            );
        }
        if relation.force_row_security {
            self.write(
                Stage::Create,
                format!("ALTER TABLE ONLY {table} FORCE ROW LEVEL SECURITY"),
            );
        }
    }

    pub(super) fn parents(&self, relation: &Relation) -> Vec<&'a Relation> {
        let parents = relation.inherits.iter();
        let parents = parents.chain(relation.partition_of.iter().map(|p| &p.parent));
        parents
            .filter_map(|name| self.catalog.relation(name))
            .collect()
    }

    /// What a child changed about the columns of its parents.
    fn inherited_differences(&mut self, relation: &Relation, parents: &[&Relation], table: &str) {
        for column in relation.columns.iter().filter(|column| column.inherited) {
            let Some(parent) = parent_column(parents, &column.name) else {
                continue;
            };
            let name = id(&column.name);
            if column.generated == Generated::No && column.default != parent.default {
                let change = match &column.default {
                    Some(default) => format!("SET DEFAULT {default}"),
                    None => "DROP DEFAULT".to_owned(),
                };
                self.write(
                    Stage::Complete,
                    format!("ALTER TABLE ONLY {table} ALTER COLUMN {name} {change}"),
                );
            }
            let own_rule = match &column.not_null {
                Some(rule) => !rule.inherited && !rule.not_validated,
                None => !column.nullable && parent.nullable,
            };
            if own_rule {
                let change = match &column.not_null {
                    Some(rule) => format!("ADD CONSTRAINT {} NOT NULL {name}", id(&rule.name)),
                    None => format!("ALTER COLUMN {name} SET NOT NULL"),
                };
                self.write(Stage::Create, format!("ALTER TABLE {table} {change}"));
            }
        }
    }

    pub(super) fn column_settings(&mut self, relation: &Relation, target: &str) {
        for column in &relation.columns {
            let mut changes = Vec::new();
            if let Some(storage) = &column.storage {
                changes.push(format!("SET STORAGE {storage}"));
            }
            if let Some(compression) = &column.compression {
                changes.push(format!("SET COMPRESSION {compression}"));
            }
            if let Some(statistics) = column.statistics {
                changes.push(format!("SET STATISTICS {statistics}"));
            }
            if !column.options.is_empty() {
                changes.push(format!("SET ({})", parameters(&column.options)));
            }
            let name = id(&column.name);
            for change in changes {
                self.write(
                    Stage::Create,
                    format!("ALTER {target} ALTER COLUMN {name} {change}"),
                );
            }
        }
    }

    /// Notes if the keys and indexes of a partitioned table have to be made
    /// from the partitions up. Otherwise the partitions get theirs, and their
    /// names, from the table.
    fn find_names_to_keep(&mut self, name: &ObjectName, relation: &Relation) {
        let parent = relation
            .partition_of
            .as_ref()
            .map(|partition| &partition.parent);
        let from_parent = parent.is_some_and(|parent| self.by_hand.contains(parent));
        if from_parent
            || relation.kind == RelationKind::PartitionedTable && self.has_named_parts(name)
        {
            self.by_hand.insert(name.clone());
        }
    }

    fn has_named_parts(&self, parent: &ObjectName) -> bool {
        self.catalog.schemas.iter().any(|schema| {
            schema.relations.iter().any(|relation| {
                let of = relation.partition_of.as_ref();
                of.is_some_and(|partition| partition.parent == *parent)
                    && (relation.indexes.iter().any(|index| {
                        let exclusion = relation.constraints.iter().any(|constraint| {
                            constraint.name == index.name
                                && constraint.kind == ConstraintKind::Exclusion
                        });
                        index.inherited
                            && (index.name != names::index(&relation.name, index, exclusion)
                                || !index.options.is_empty()
                                || index.tablespace.is_some())
                    }) || relation.kind == RelationKind::PartitionedTable
                        && self.has_named_parts(&name_of(schema, relation)))
            })
        })
    }

    pub(super) fn indexes(&mut self, schema: &Schema, relation: &Relation) {
        let name = name_of(schema, relation);
        let table = qualified(&name);
        self.object = ObjectRef::new(ObjectKind::Relation(relation.kind), name.clone());
        let by_hand = self.by_hand.contains(&name);
        // A partition that was made on its own needs its indexes as well.
        let attached = relation.partition_of.is_some()
            && shape(relation, &self.parents(relation)) == Shape::Own;
        for constraint in relation.constraints.iter().filter(|c| by_hand && is_key(c)) {
            let line = named(&constraint.name, &constraint.definition);
            self.write(Stage::Keys, format!("ALTER TABLE {table} ADD {line}"));
        }
        for index in &relation.indexes {
            let full = qualified(&ObjectName::new(schema.name.clone(), index.name.clone()));
            if !index.constraint && (!index.inherited || by_hand || attached) {
                self.write(Stage::Indexes, index.definition.clone());
            }
            if index.constraint && !index.options.is_empty() {
                let options = parameters(&index.options);
                self.write(
                    Stage::AfterIndexes,
                    format!("ALTER INDEX {full} SET ({options})"),
                );
            }
            if let Some(tablespace) = &index.tablespace {
                let tablespace = id(tablespace);
                self.write(
                    Stage::AfterIndexes,
                    format!("ALTER INDEX {full} SET TABLESPACE {tablespace}"),
                );
            }
            if index.clustered {
                let index = id(&index.name);
                let word = relation_word(match relation.kind {
                    RelationKind::MaterializedView => RelationKind::MaterializedView,
                    _ => RelationKind::Table,
                });
                self.write(
                    Stage::AfterIndexes,
                    format!("ALTER {word} {table} CLUSTER ON {index}"),
                );
            }
            self.comment(
                Stage::Comments,
                &format!("INDEX {full}"),
                index.comment.as_deref(),
            );
        }
        let identity = match &relation.replica_identity {
            ReplicaIdentity::Default => return,
            ReplicaIdentity::Nothing => "NOTHING".to_owned(),
            ReplicaIdentity::Full => "FULL".to_owned(),
            ReplicaIdentity::Index(index) => format!("USING INDEX {}", id(index)),
        };
        self.write(
            Stage::AfterIndexes,
            format!("ALTER TABLE ONLY {table} REPLICA IDENTITY {identity}"),
        );
    }

    /// Triggers, rules, policies, and the comments on them.
    fn reactions(&mut self, relation: &Relation, name: &ObjectName) {
        let table = qualified(name);
        let constraints = relation.constraints.iter().map(|c| (&c.name, &c.comment));
        let keys = relation.foreign_keys.iter().map(|k| (&k.name, &k.comment));
        for (constraint, comment) in constraints.chain(keys).filter(|(name, _)| !name.is_empty()) {
            let target = format!("CONSTRAINT {} ON {table}", id(constraint));
            self.comment(Stage::Comments, &target, comment.as_deref());
        }
        for statistics in &relation.statistics {
            self.write(Stage::Reactions, statistics.definition.clone());
            let target = format!("STATISTICS {}", qualified(&statistics.name));
            self.comment(Stage::Comments, &target, statistics.comment.as_deref());
        }
        for trigger in &relation.triggers {
            self.trigger(relation, trigger, &table);
        }
        for rule in &relation.rules {
            self.rule(rule, &table);
        }
        for policy in &relation.policies {
            self.policy(policy, &table);
        }
    }

    pub(super) fn trigger(&mut self, relation: &Relation, trigger: &Trigger, table: &str) {
        let mut before = Firing::Origin;
        if trigger.inherited {
            let parents = self.parents(relation);
            let mut triggers = parents.iter().flat_map(|parent| &parent.triggers);
            let same = triggers.find(|other| other.name == trigger.name);
            before = same.map_or(Firing::Origin, |other| other.mode);
        } else {
            self.write(Stage::Reactions, trigger.definition.clone());
        }
        let name = id(&trigger.name);
        if trigger.mode != before {
            let change = firing(trigger.mode);
            self.write(
                Stage::Reactions,
                format!("ALTER TABLE {table} {change} TRIGGER {name}"),
            );
        }
        let target = format!("TRIGGER {name} ON {table}");
        self.comment(Stage::Comments, &target, trigger.comment.as_deref());
    }

    pub(super) fn rule(&mut self, rule: &Rule, table: &str) {
        self.write(Stage::Reactions, rule.definition.clone());
        let name = id(&rule.name);
        if rule.mode != Firing::Origin {
            let change = firing(rule.mode);
            self.write(
                Stage::Reactions,
                format!("ALTER TABLE {table} {change} RULE {name}"),
            );
        }
        let target = format!("RULE {name} ON {table}");
        self.comment(Stage::Comments, &target, rule.comment.as_deref());
    }

    pub(super) fn policy(&mut self, policy: &Policy, table: &str) {
        self.write(Stage::Reactions, self::policy(policy, table));
        let target = format!("POLICY {} ON {table}", id(&policy.name));
        self.comment(Stage::Comments, &target, policy.comment.as_deref());
    }

    /// One part of a table, as it would be added to it.
    pub(super) fn part(
        &mut self,
        schema: &'a Schema,
        relation: &'a Relation,
        object: &ObjectRef,
    ) -> Option<()> {
        self.object = object.clone();
        let detail = object.detail.as_deref()?;
        let name = name_of(schema, relation);
        let table = qualified(&name);
        let add = |definition: &str| {
            format!(
                "ALTER TABLE {table} ADD CONSTRAINT {} {definition}",
                id(detail)
            )
        };
        match object.kind {
            ObjectKind::Column => {
                let column = relation.column(detail)?;
                let sequence = schema.sequences.iter().find(|sequence| {
                    let owner = sequence.owned_by.as_ref();
                    sequence.identity
                        && owner.is_some_and(|(table, column)| *table == name && column == detail)
                });
                let definition = self::column(column, sequence.map(|sequence| (&name, sequence)));
                self.write(
                    Stage::Create,
                    format!("ALTER TABLE {table} ADD COLUMN {definition}"),
                );
                let target = format!("COLUMN {table}.{}", id(detail));
                self.comment(Stage::Comments, &target, column.comment.as_deref());
            }
            ObjectKind::Constraint => {
                let constraint = relation.constraints.iter().find(|c| c.name == detail)?;
                self.write(Stage::Create, add(&constraint.definition));
                let target = format!("CONSTRAINT {} ON {table}", id(detail));
                self.comment(Stage::Comments, &target, constraint.comment.as_deref());
            }
            ObjectKind::ForeignKey => {
                let key = relation
                    .foreign_keys
                    .iter()
                    .find(|key| key.name == detail)?;
                self.write(Stage::Create, add(&key.definition));
                let target = format!("CONSTRAINT {} ON {table}", id(detail));
                self.comment(Stage::Comments, &target, key.comment.as_deref());
            }
            ObjectKind::Index => {
                let index = relation.indexes.iter().find(|index| index.name == detail)?;
                self.write(Stage::Create, index.definition.clone());
                let name = ObjectName::new(schema.name.clone(), detail);
                let target = format!("INDEX {}", qualified(&name));
                self.comment(Stage::Comments, &target, index.comment.as_deref());
            }
            ObjectKind::Trigger => {
                let trigger = relation.triggers.iter().find(|t| t.name == detail)?;
                self.trigger(relation, trigger, &table);
            }
            ObjectKind::Policy => {
                let policy = relation.policies.iter().find(|p| p.name == detail)?;
                self.policy(policy, &table);
            }
            ObjectKind::Rule => {
                let rule = relation.rules.iter().find(|rule| rule.name == detail)?;
                self.rule(rule, &table);
            }
            _ => return None,
        }
        Some(())
    }

    /// `serial` and its kind, if that word says everything about the column
    /// and its sequence.
    pub(super) fn serial(
        &self,
        schema: &Schema,
        relation: &Relation,
        column: &Column,
    ) -> Option<&'static str> {
        let default = column.default.as_ref()?;
        let sequence = schema.sequences.iter().find(|sequence| {
            let owner = sequence.owned_by.as_ref();
            owner.is_some_and(|(table, owner)| {
                *owner == column.name && table.name == relation.name && table.schema == schema.name
            })
        })?;
        let name = default
            .strip_prefix("nextval('")?
            .strip_suffix("'::regclass)")?;
        let usual = !sequence.identity
            && !column.nullable
            && !column.inherited
            && sequence.name == names::automatic(&relation.name, &column.name, "seq")
            && unquoted(&name.replace("''", "'")) == [schema.name.as_str(), &sequence.name]
            && sequence.type_name == column.type_name
            && sequence.owner == relation.owner
            && sequence.unlogged == relation.unlogged
            && sequence.comment.is_none()
            && sequence.privileges.is_empty()
            && objects::sequence_options(sequence).is_empty();
        match column.type_name.as_str() {
            _ if !usual => None,
            "smallint" => Some("smallserial"),
            "integer" => Some("serial"),
            "bigint" => Some("bigserial"),
            _ => None,
        }
    }
}

/// The parts of a name such as `shop."Order"`.
pub(super) fn unquoted(name: &str) -> Vec<String> {
    let rules = PostgresDialect.lex_rules();
    let names = tokens(name, rules).filter_map(|token| {
        let text = &name[token.range];
        match token.kind {
            TokenKind::Word => Some(text.to_owned()),
            TokenKind::QuotedIdentifier => {
                let inner = text.strip_prefix('"')?.strip_suffix('"')?;
                Some(inner.replace("\"\"", "\""))
            }
            _ => None,
        }
    });
    names.collect()
}

pub(super) fn query(relation: &Relation) -> String {
    let query = relation.definition.as_deref().unwrap_or_default();
    query.trim().trim_end_matches(';').to_owned()
}

pub(super) fn storage(relation: &Relation) -> String {
    let mut sql = String::new();
    if let Some(method) = &relation.access_method {
        sql += &format!(" USING {}", id(method));
    }
    if !relation.options.is_empty() {
        sql += &format!(" WITH ({})", parameters(&relation.options));
    }
    if let Some(tablespace) = &relation.tablespace {
        sql += &format!(" TABLESPACE {}", id(tablespace));
    }
    sql
}

pub(super) fn firing(mode: Firing) -> &'static str {
    match mode {
        Firing::Origin => "ENABLE",
        Firing::Never => "DISABLE",
        Firing::Replica => "ENABLE REPLICA",
        Firing::Always => "ENABLE ALWAYS",
    }
}

pub(super) fn parent_column<'a>(parents: &[&'a Relation], name: &str) -> Option<&'a Column> {
    parents.iter().find_map(|parent| parent.column(name))
}

/// The parents only pass on their columns in their own order. A table that
/// was made to inherit later can have another.
fn shape(relation: &Relation, parents: &[&Relation]) -> Shape {
    let inherited = relation.columns.iter().filter(|column| column.inherited);
    if relation.partition_of.is_some() {
        let Some(parent) = parents.first() else {
            // Without the parent there is nothing to compare with.
            return Shape::Taken;
        };
        let same = parent.columns.len() == relation.columns.len()
            && parent.columns.iter().zip(&relation.columns).all(|(a, b)| {
                (&a.name, &a.type_name, &a.collation) == (&b.name, &b.type_name, &b.collation)
                    && (a.generated == b.generated || a.is_identity() || b.is_identity())
            });
        return if same { Shape::Taken } else { Shape::Own };
    }
    if relation.of_type.is_some() {
        return Shape::Taken;
    }
    if relation.inherits.is_empty() {
        return Shape::Own;
    }
    if parents.len() < relation.inherits.len() {
        // Some parent isn't known, so its columns can only be left to it.
        return match inherited.count() {
            0 => Shape::Own,
            _ => Shape::Inherited,
        };
    }
    let mut expected: Vec<&str> = Vec::new();
    for column in parents.iter().flat_map(|parent| &parent.columns) {
        if !expected.contains(&column.name.as_str()) {
            expected.push(&column.name);
        }
    }
    let starts_with = relation.columns.len() >= expected.len()
        && relation
            .columns
            .iter()
            .zip(&expected)
            .all(|(a, b)| a.name == *b);
    match starts_with {
        true => Shape::Inherited,
        false => Shape::Own,
    }
}

impl Column {
    fn is_identity(&self) -> bool {
        matches!(
            self.generated,
            Generated::IdentityAlways | Generated::IdentityByDefault
        )
    }
}

/// What a partition or typed table says about a column it doesn't declare.
fn override_column(column: &Column, parent: Option<&Column>, table: &str) -> Option<String> {
    let mut sql = String::new();
    let same_default = parent.is_some_and(|parent| parent.default == column.default);
    if let (Generated::No, Some(default), false) =
        (&column.generated, &column.default, same_default)
    {
        sql += &format!(" DEFAULT {default}");
    }
    let own_rule = match (&column.not_null, parent) {
        (Some(rule), _) => !rule.inherited,
        (None, Some(parent)) => parent.nullable,
        (None, None) => !column.inherited,
    };
    if own_rule {
        sql += &not_null(column, table);
    }
    match sql.is_empty() {
        true => None,
        false => Some(format!("{}{sql}", id(&column.name))),
    }
}

/// Used by [`objects`] for text in lists.
pub(super) fn literals(texts: &[String]) -> Vec<String> {
    texts.iter().map(|text| literal(text)).collect()
}

/// `CREATE POLICY …`
pub(super) fn policy(policy: &Policy, table: &str) -> String {
    let mut sql = format!("CREATE POLICY {} ON {table}", id(&policy.name));
    if !policy.permissive {
        sql += " AS RESTRICTIVE";
    }
    if policy.command != "ALL" {
        sql += &format!(" FOR {}", policy.command);
    }
    if policy.roles != ["public"] {
        sql += &format!(" TO {}", ids(&policy.roles));
    }
    if let Some(using) = &policy.using {
        sql += &format!("\n    USING {}", wrapped(using));
    }
    if let Some(check) = &policy.check {
        sql += &format!("\n    WITH CHECK {}", wrapped(check));
    }
    sql
}

/// A constraint as it stands in `CREATE TABLE`. The name can be left to the
/// server.
pub(super) fn named(name: &str, definition: &str) -> String {
    match name.is_empty() {
        true => definition.to_owned(),
        false => format!("CONSTRAINT {} {definition}", id(name)),
    }
}
