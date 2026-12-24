//! Tables as somebody plans them, kept in a file rather than in a database.
//!
//! A [`Model`] holds a [`Catalog`], so whatever works with one works here as
//! well: the designer for tables, the diagram, and everything that writes DDL.
//! It has tables with what belongs to them, and the types and sequences these
//! need. Views and routines stay a matter of the database, and so do owners,
//! rights, and triggers: a [`Comparison`] leaves them as they are there.

mod compare;
mod file;
#[cfg(test)]
mod tests;

use std::{collections::BTreeSet, sync::Arc};

use crate::{
    catalog::*,
    ddl::{Change, ChangeOptions, DdlWriter, Options, Problem, Renames, Script, TableDesign},
    diagram::Look,
    dialect::Dialect,
    driver,
};

pub use compare::{Comparison, Difference, State};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    /// The kind of database it is for, see [`driver::by_id`].
    pub driver: String,
    pub catalog: Catalog,
    /// What had another name before, so that a database that still has the old
    /// one gets the new one instead of a new table.
    pub renames: Renames,
    pub look: Look,
}

/// Which types are the usual ones for a column that was just added.
const NUMBERS: [&str; 2] = ["bigint", "integer"];

impl Model {
    pub fn new(driver: &str, schema: &str) -> Self {
        let mut model = Self {
            driver: driver.to_owned(),
            ..Self::default()
        };
        model.add_schema(schema);
        model
    }

    /// These tables of a database, with the types and sequences they need.
    pub fn of(driver: &str, catalog: &Catalog, tables: &BTreeSet<ObjectName>) -> Self {
        let mut model = Self {
            driver: driver.to_owned(),
            ..Self::default()
        };
        model.take(catalog, tables);
        model
    }

    pub fn dialect(&self) -> Option<&'static dyn Dialect> {
        Some(driver::by_id(&self.driver)?.dialect())
    }

    pub fn ddl(&self) -> Option<&'static dyn DdlWriter> {
        self.dialect()?.ddl()
    }

    pub fn add_schema(&mut self, name: &str) {
        if self.catalog.schema(name).is_none() {
            put(&mut self.catalog, empty_schema(name));
        }
    }

    /// Puts these tables in, or replaces them if they are there already.
    pub fn take(&mut self, from: &Catalog, tables: &BTreeSet<ObjectName>) {
        let (types, sequences) = needed(from, tables);
        for schema in &from.schemas {
            let is_chosen =
                |name: &str| tables.contains(&ObjectName::new(schema.name.clone(), name));
            let relations: Vec<Relation> = schema
                .relations
                .iter()
                .filter(|relation| is_chosen(&relation.name) && is_table(relation))
                .map(bare_relation)
                .collect();
            let is_needed = |all: &BTreeSet<ObjectName>, name: &str| {
                all.contains(&ObjectName::new(schema.name.clone(), name))
            };
            let types: Vec<DataType> = schema
                .types
                .iter()
                .filter(|one| is_needed(&types, &one.name))
                .map(bare_type)
                .collect();
            let sequences: Vec<Sequence> = schema
                .sequences
                .iter()
                .filter(|one| is_needed(&sequences, &one.name))
                .map(bare_sequence)
                .collect();
            if relations.is_empty() && types.is_empty() && sequences.is_empty() {
                continue;
            }
            let mut own = match self.catalog.schema(&schema.name) {
                Some(own) => (**own).clone(),
                None => Schema {
                    comment: schema.comment.clone(),
                    collation: schema.collation.clone(),
                    ..empty_schema(&schema.name)
                },
            };
            // Sequences go with their tables.
            own.sequences.retain(|sequence| {
                let owner = sequence.owned_by.as_ref();
                !owner.is_some_and(|(table, _)| tables.contains(table))
            });
            replace(&mut own.relations, relations, |one| &one.name);
            replace(&mut own.types, types, |one| &one.name);
            replace(&mut own.sequences, sequences, |one| &one.name);
            put(&mut self.catalog, own);
        }
        // What has just come from there has its right name.
        let is_new = |name: &ObjectName| tables.contains(name);
        self.renames.objects.retain(|(_, now)| !is_new(now));
        let names = self.renames.clone();
        self.renames
            .columns
            .retain(|(table, ..)| !is_new(&new_name(&names, table)));
    }

    /// After these were brought into a database: takes over how it writes
    /// them, such as the names it made up. Unlike with [`take`](Self::take),
    /// other databases still get to know what had another name.
    pub fn settle(&mut self, now: &Catalog, tables: &BTreeSet<ObjectName>) {
        let renames = self.renames.clone();
        self.take(now, tables);
        self.renames = renames;
    }

    /// The names of all tables, in order.
    pub fn tables(&self) -> impl Iterator<Item = (ObjectName, &Relation)> {
        self.catalog.schemas.iter().flat_map(|schema| {
            let all = schema.relations.iter();
            all.map(|table| {
                (
                    ObjectName::new(schema.name.clone(), table.name.clone()),
                    table,
                )
            })
        })
    }

    /// A table to work on. The baseline of the design stays empty, as there
    /// is no server that would have it: give it to [`changed`](Self::changed).
    pub fn design(&self, table: &ObjectName) -> Option<TableDesign> {
        let mut design = TableDesign::open(Arc::new(self.catalog.clone()), table)?;
        design.baseline = None;
        Some(design)
    }

    /// A new table with a key, which is what most of them have.
    pub fn draft(&self, schema: &str) -> TableDesign {
        let mut design = TableDesign::create(schema);
        let is_taken = |name: &str| {
            let schema = self.catalog.schema(schema);
            schema.is_some_and(|schema| schema.relation(name).is_some())
        };
        design.name.name = unused("new_table", is_taken);
        design.names = vec!["id".into()];
        let key = design.table.columns[0].name.clone();
        design.table.columns[0].nullable = false;
        if let Some(ddl) = self.ddl() {
            let known = ddl.type_names();
            let number = NUMBERS.iter().find(|name| known.contains(name));
            design.table.columns[0].type_name = number.map_or("integer", |name| name).to_owned();
            design.table.constraints.push(Constraint {
                kind: ConstraintKind::PrimaryKey,
                columns: vec![key],
                validated: true,
                ..Constraint::default()
            });
            design.define_constraint(ddl, 0);
        }
        design
    }

    /// The model with a table as it was designed. `self` has to be what it was
    /// when the design was opened, as what refers to columns by an old name
    /// gets the new one. `opened` is `None` for a new table.
    pub fn changed(
        &self,
        opened: Option<&ObjectName>,
        design: &TableDesign,
    ) -> Result<Self, Vec<Problem>> {
        let mut problems = design.problems();
        let is_other = opened != Some(&design.name);
        if is_other && self.catalog.relation(&design.name).is_some() {
            let text = format!("There is another table called {}.", design.name.name);
            problems.push(Problem::Part(text));
        }
        let Some(ddl) = self.ddl().filter(|_| problems.is_empty()) else {
            return Err(problems);
        };
        // With itself as the baseline, a design knows what else has to follow.
        let mut design = design.clone();
        design.baseline = opened.map(|_| Arc::new(self.catalog.clone()));
        design.original = opened.unwrap_or(&design.name).clone();
        let changed = design.changed(ddl);
        let mut model = self.clone();
        match opened {
            Some(_) => model.catalog = changed.to,
            None => {
                let name = design.name.clone();
                for schema in &changed.to.schemas {
                    let mut own = match model.catalog.schema(&schema.name) {
                        Some(own) => (**own).clone(),
                        None => empty_schema(&schema.name),
                    };
                    if let Some(table) = schema.relation(&name.name) {
                        replace(&mut own.relations, vec![table.clone()], |one| &one.name);
                    }
                    replace(&mut own.sequences, schema.sequences.clone(), |one| {
                        &one.name
                    });
                    put(&mut model.catalog, own);
                }
            }
        }
        // Columns go by what their table is called until now.
        for (table, old, now) in &changed.renames.columns {
            model.renamed_column(table, old, now);
        }
        for (object, now) in &changed.renames.objects {
            model.renamed(object, now);
        }
        Ok(model)
    }

    fn renamed(&mut self, object: &ObjectRef, now: &ObjectName) {
        self.look.rename(&object.name, now);
        let known = self.renames.objects.iter_mut();
        match known.into_iter().find(|(_, name)| *name == object.name) {
            Some((_, name)) => name.clone_from(now),
            None => self.renames.objects.push((object.clone(), now.clone())),
        }
        // Back to what it was.
        self.renames.objects.retain(|(old, now)| old.name != *now);
    }

    fn renamed_column(&mut self, table: &ObjectName, old: &str, now: &str) {
        let first = first_name(&self.renames, table);
        let mut known = self.renames.columns.iter_mut();
        match known.find(|(of, _, name)| *of == first && name == old) {
            Some((_, _, name)) => now.clone_into(name),
            None => (self.renames.columns).push((first, old.to_owned(), now.to_owned())),
        }
        self.renames.columns.retain(|(_, old, now)| old != now);
    }

    /// Takes tables out, with the foreign keys that lead to them.
    pub fn remove(&mut self, tables: &BTreeSet<ObjectName>) {
        let names = self.renames.clone();
        let mut schemas = std::mem::take(&mut self.catalog.schemas);
        for schema in &mut schemas {
            let schema = Arc::make_mut(schema);
            let name = schema.name.clone();
            schema.relations.retain(|table| {
                !tables.contains(&ObjectName::new(name.clone(), table.name.clone()))
            });
            for table in &mut schema.relations {
                (table.foreign_keys).retain(|key| !tables.contains(&key.references));
            }
            schema.sequences.retain(|sequence| {
                let owner = sequence.owned_by.as_ref();
                !owner.is_some_and(|(table, _)| tables.contains(table))
            });
        }
        self.catalog.schemas = schemas;
        self.renames
            .objects
            .retain(|(_, now)| !tables.contains(now));
        (self.renames.columns).retain(|(table, ..)| !tables.contains(&new_name(&names, table)));
        for table in tables {
            self.look.forget(table);
        }
    }

    /// Adds a foreign key. Without columns to refer to, it takes the primary
    /// key, and without columns of its own, it adds them.
    pub fn relate(
        &mut self,
        from: (&ObjectName, Option<&str>),
        to: (&ObjectName, Option<&str>),
    ) -> Result<(), String> {
        let (table, other) = (from.0, to.0);
        let find = |name: &ObjectName| {
            let found = self.catalog.relation(name);
            found.ok_or_else(|| format!("There is no table {name}."))
        };
        let target = find(other)?;
        let referenced: Vec<String> = match to.1 {
            Some(column) => vec![column.to_owned()],
            None => {
                let key = target.primary_key().map(|key| key.columns.clone());
                key.ok_or_else(|| format!("{} has no primary key to refer to.", other.name))?
            }
        };
        if !has_unique(target, &referenced) {
            return Err(format!(
                "Only a key can be referred to, and {} ({}) isn't one.",
                other.name,
                referenced.join(", ")
            ));
        }
        if from.1.is_some() && referenced.len() != 1 {
            return Err(format!(
                "The key of {} has {} columns. Add this relation among the foreign keys of {}.",
                other.name,
                referenced.len(),
                table.name
            ));
        }
        let types: Vec<Column> = referenced
            .iter()
            .filter_map(|name| target.column(name).cloned())
            .collect();
        let source = find(table)?;
        let Some(mut design) = self.design(table) else {
            return Err(format!("There is no table {table}."));
        };
        let columns: Vec<String> = match from.1 {
            Some(column) => vec![column.to_owned()],
            None => {
                let mut added = Vec::new();
                for column in &types {
                    let base = format!("{}_{}", singular(&other.name), column.name);
                    let name = unused(&base, |name| source.column(name).is_some());
                    let key = design.add_column(usize::MAX);
                    let ix = design.names.len() - 1;
                    design.names[ix] = name;
                    design.table.columns[ix].type_name = plain_number(&column.type_name);
                    added.push(key);
                }
                added
            }
        };
        let is_there = source.foreign_keys.iter().any(|key| {
            key.columns == columns
                && key.references == *other
                && key.referenced_columns == referenced
        });
        if is_there {
            return Err("There is a relation like this already.".into());
        }
        let ddl = self.ddl().ok_or("This kind of database isn't known.")?;
        design.table.foreign_keys.push(ForeignKey {
            columns,
            references: other.clone(),
            referenced_columns: referenced,
            validated: true,
            ..ForeignKey::default()
        });
        let ix = design.table.foreign_keys.len() - 1;
        design.define_foreign_key(ddl, ix);
        match self.changed(Some(table), &design) {
            Ok(model) => {
                *self = model;
                Ok(())
            }
            Err(problems) => Err(problems
                .first()
                .map(ToString::to_string)
                .unwrap_or_default()),
        }
    }

    /// Takes a foreign key out again. Its columns stay.
    pub fn unrelate(&mut self, table: &ObjectName, key: &ForeignKey) {
        self.edit(table, |table| {
            let same = |other: &ForeignKey| {
                other.name == key.name
                    && other.columns == key.columns
                    && other.references == key.references
            };
            table.foreign_keys.retain(|other| !same(other));
        });
    }

    fn edit(&mut self, table: &ObjectName, edit: impl FnOnce(&mut Relation)) {
        let mut schemas = self.catalog.schemas.iter_mut();
        let Some(schema) = schemas.find(|schema| schema.name == table.schema) else {
            return;
        };
        let relations = &mut Arc::make_mut(schema).relations;
        if let Some(relation) = relations.iter_mut().find(|other| other.name == table.name) {
            edit(relation);
        }
    }

    /// What is wrong with it as a whole, one sentence each.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, table) in self.tables() {
            for key in &table.foreign_keys {
                let Some(target) = self.catalog.relation(&key.references) else {
                    problems.push(format!(
                        "{} refers to {}, which isn't in the model.",
                        name.name, key.references
                    ));
                    continue;
                };
                let referenced = match key.referenced_columns.is_empty() {
                    true => target.primary_key().map(|key| key.columns.clone()),
                    false => Some(key.referenced_columns.clone()),
                };
                if !referenced.is_some_and(|columns| has_unique(target, &columns)) {
                    problems.push(format!(
                        "{} refers to ({}) of {}, which isn't a key.",
                        name.name,
                        key.referenced_columns.join(", "),
                        target.name
                    ));
                }
            }
        }
        problems
    }

    /// Everything that a new database needs to have these tables.
    pub fn script(&self) -> Option<Script> {
        let options = ChangeOptions {
            include: Options {
                owners: false,
                privileges: false,
                comments: true,
            },
            ..ChangeOptions::default()
        };
        // As a change of an empty one, since that works out what a table lacks
        // that was planned here.
        let plan = self.ddl()?.alter(Change {
            from: &Catalog::default(),
            to: &self.catalog,
            renames: &Renames::default(),
            options: &options,
        })?;
        Some(Script {
            steps: plan.steps.into_iter().map(|step| step.step).collect(),
            delimiter: None,
        })
    }
}

/// Under which name a table was known first.
fn first_name(renames: &Renames, now: &ObjectName) -> ObjectName {
    let mut all = renames.objects.iter();
    let known = all.find(|(_, name)| name == now);
    known.map_or_else(|| now.clone(), |(old, _)| old.name.clone())
}

/// The other way round.
fn new_name(renames: &Renames, first: &ObjectName) -> ObjectName {
    let mut all = renames.objects.iter();
    let known = all.find(|(old, _)| old.name == *first);
    known.map_or_else(|| first.clone(), |(_, now)| now.clone())
}

fn has_unique(table: &Relation, columns: &[String]) -> bool {
    let mut wanted = columns.to_vec();
    wanted.sort();
    let is_same = |other: Vec<String>| {
        let mut other = other;
        other.sort();
        other == wanted
    };
    let keys = table.constraints.iter().filter(|constraint| {
        matches!(
            constraint.kind,
            ConstraintKind::PrimaryKey | ConstraintKind::Unique
        )
    });
    let indexes = (table.indexes.iter()).filter(|index| index.unique && index.predicate.is_none());
    keys.map(|key| key.columns.clone()).any(is_same)
        || indexes
            .filter_map(|index| index.columns.iter().cloned().collect::<Option<Vec<_>>>())
            .any(is_same)
}

/// A name that isn't taken, with a number behind it if need be.
fn unused(base: &str, is_taken: impl Fn(&str) -> bool) -> String {
    let numbered = (2..).map(|number| format!("{base}_{number}"));
    let mut names = std::iter::once(base.to_owned()).chain(numbered);
    names.find(|name| !is_taken(name)).unwrap_or_default()
}

/// `customer` for `customers`, good enough for a proposal.
fn singular(name: &str) -> &str {
    match name.strip_suffix('s') {
        Some(one) if !one.ends_with('s') && !one.is_empty() => one,
        _ => name,
    }
}

/// The type of a column that refers to one of this type, which may count up.
fn plain_number(type_name: &str) -> String {
    match type_name.trim().to_lowercase().as_str() {
        "serial" | "serial4" => "integer".into(),
        "bigserial" | "serial8" => "bigint".into(),
        "smallserial" | "serial2" => "smallint".into(),
        _ => type_name.to_owned(),
    }
}

fn empty_schema(name: &str) -> Schema {
    Schema {
        name: name.to_owned(),
        loaded: true,
        ..Schema::default()
    }
}

/// Everything in a catalog is sorted by name.
fn put(catalog: &mut Catalog, schema: Schema) {
    replace(&mut catalog.schemas, vec![Arc::new(schema)], |one| {
        &one.name
    });
}

fn replace<T>(all: &mut Vec<T>, new: Vec<T>, name: fn(&T) -> &String) {
    all.retain(|old| !new.iter().any(|new| name(new) == name(old)));
    all.extend(new);
    all.sort_by(|a, b| name(a).cmp(name(b)));
}

fn is_table(relation: &Relation) -> bool {
    matches!(
        relation.kind,
        RelationKind::Table | RelationKind::PartitionedTable
    )
}

/// Whether a name stands in SQL as a word of its own.
fn mentions(sql: &str, name: &str) -> bool {
    let is_part = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    sql.match_indices(name).any(|(at, _)| {
        !sql[..at].ends_with(is_part) && !sql[at + name.len()..].starts_with(is_part)
    })
}

/// The types and sequences that these tables can't be without.
fn needed(
    catalog: &Catalog,
    tables: &BTreeSet<ObjectName>,
) -> (BTreeSet<ObjectName>, BTreeSet<ObjectName>) {
    let mut texts: Vec<String> = Vec::new();
    for table in tables.iter().filter_map(|name| catalog.relation(name)) {
        for column in &table.columns {
            texts.push(column.type_name.clone());
            texts.extend(column.default.clone());
            if let Generated::Stored(sql) | Generated::Virtual(sql) = &column.generated {
                texts.push(sql.clone());
            }
        }
        texts.extend(table.constraints.iter().map(|one| one.definition.clone()));
        texts.extend(table.of_type.clone());
    }
    let mut types = BTreeSet::new();
    // Types are made of other types.
    loop {
        let mut found = Vec::new();
        for schema in catalog.schemas.iter().filter(|schema| !schema.system) {
            for one in &schema.types {
                let name = ObjectName::new(schema.name.clone(), one.name.clone());
                if one.extension.is_none()
                    && !types.contains(&name)
                    && texts.iter().any(|text| mentions(text, &one.name))
                {
                    texts.extend(one.fields.iter().map(|field| field.type_name.clone()));
                    texts.extend(one.domain.iter().map(|domain| domain.base_type.clone()));
                    texts.extend(one.parts.iter().cloned());
                    found.push(name);
                }
            }
        }
        if found.is_empty() {
            break;
        }
        types.extend(found);
    }
    let mut sequences = BTreeSet::new();
    for schema in catalog.schemas.iter().filter(|schema| !schema.system) {
        for one in &schema.sequences {
            let is_owned = (one.owned_by.as_ref()).is_some_and(|(table, _)| tables.contains(table));
            if is_owned || !one.identity && texts.iter().any(|text| mentions(text, &one.name)) {
                sequences.insert(ObjectName::new(schema.name.clone(), one.name.clone()));
            }
        }
    }
    (types, sequences)
}

/// Only what is planned, without what a server adds or counts.
fn bare_relation(relation: &Relation) -> Relation {
    let names: BTreeSet<&String> = relation.constraints.iter().map(|one| &one.name).collect();
    Relation {
        name: relation.name.clone(),
        kind: relation.kind,
        comment: relation.comment.clone(),
        columns: relation.columns.iter().map(bare_column).collect(),
        constraints: relation.constraints.clone(),
        foreign_keys: relation.foreign_keys.clone(),
        // Those of keys come with them.
        indexes: (relation.indexes.iter())
            .filter(|index| !(index.constraint && names.contains(&index.name)))
            .map(|index| Index {
                id: 0,
                ..index.clone()
            })
            .collect(),
        policies: relation.policies.clone(),
        row_security: relation.row_security,
        force_row_security: relation.force_row_security,
        partition_key: relation.partition_key.clone(),
        partition_of: relation.partition_of.clone(),
        partitions: relation.partitions.clone(),
        unlogged: relation.unlogged,
        inherits: relation.inherits.clone(),
        options: relation.options.clone(),
        of_type: relation.of_type.clone(),
        ..Relation::default()
    }
}

fn bare_column(column: &Column) -> Column {
    Column {
        number: 0,
        type_id: 0,
        category: Default::default(),
        not_null: None,
        storage: None,
        compression: None,
        statistics: None,
        options: Vec::new(),
        foreign_options: Vec::new(),
        privileges: Privileges::default(),
        ..column.clone()
    }
}

fn bare_type(one: &DataType) -> DataType {
    DataType {
        id: 0,
        owner: String::new(),
        privileges: Privileges::default(),
        extension: None,
        depends_on: Vec::new(),
        ..one.clone()
    }
}

fn bare_sequence(one: &Sequence) -> Sequence {
    Sequence {
        id: 0,
        owner: String::new(),
        privileges: Privileges::default(),
        extension: None,
        ..one.clone()
    }
}
