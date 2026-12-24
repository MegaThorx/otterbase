//! A model next to a database.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use super::{Model, bare_relation, is_table, needed, put, replace};
use crate::{
    catalog::*,
    ddl::{Baseline, Change, ChangeOptions, DdlWriter, Options, Plan, Renames},
};

/// How an object differs, seen from the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Only the model has it.
    Missing,
    Different,
    /// Only the database has it.
    Extra,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// A table, or a type or sequence on its own.
    pub object: ObjectRef,
    /// What the database still calls it.
    pub was: Option<ObjectName>,
    pub state: State,
    /// What would bring the database up to date, without what it needs.
    pub sql: String,
}

/// Where a model and a database differ. Get a plan for the database from
/// [`plan`](Self::plan), or bring the model up to date with
/// [`take`](Self::take).
pub struct Comparison {
    ddl: &'static dyn DdlWriter,
    major: u32,
    /// The database as it was read, with definitions.
    now: Catalog,
    /// The model, with the name that the schema has in the database.
    model: Model,
    /// The schema of the model and what the database calls it.
    schema: Option<(String, String)>,
    pub differences: Vec<Difference>,
}

impl Comparison {
    /// `now` has to be read with definitions. `schema` compares one schema of
    /// the model with one of another name. `None` if tables of this database
    /// can't be changed.
    pub fn new(
        ddl: &'static dyn DdlWriter,
        major: u32,
        model: &Model,
        now: &Catalog,
        schema: Option<(&str, &str)>,
    ) -> Option<Self> {
        if !ddl.can_alter() {
            return None;
        }
        let schema = schema.filter(|(from, to)| from != to);
        let mut comparison = Self {
            ddl,
            major,
            now: now.clone(),
            model: match schema {
                Some((from, to)) => with_schema(ddl, model, from, to),
                None => model.clone(),
            },
            schema: schema.map(|(from, to)| (from.to_owned(), to.to_owned())),
            differences: Vec::new(),
        };
        // The database knows its own schemas, whatever the model says of them.
        comparison.differences = comparison.find();
        Some(comparison)
    }

    fn find(&self) -> Vec<Difference> {
        let mut all: BTreeSet<ObjectName> = self.model.tables().map(|(name, _)| name).collect();
        for schema in &self.model.catalog.schemas {
            let types = schema.types.iter().map(|one| &one.name);
            all.extend(types.map(|name| ObjectName::new(schema.name.clone(), name.clone())));
        }
        let renames = self.renames(&all);
        let was = |name: &ObjectName| {
            let mut known = renames.objects.iter();
            let known = known.find(|(_, now)| now == name);
            known.map(|(old, _)| old.name.clone())
        };
        let (to, _) = self.target(&all);
        let plan = self.alter(&to, &renames);
        // Each step belongs to a table, or to whatever stands on its own.
        let mut found: BTreeMap<ObjectName, (ObjectKind, Vec<&str>)> = BTreeMap::new();
        for step in &plan.steps {
            let object = &step.step.object;
            let owner = |catalog: &Catalog| {
                let schema = catalog.schema(&object.name.schema)?;
                let sequence = schema.sequence(&object.name.name)?;
                Some(sequence.owned_by.clone()?.0)
            };
            let (kind, name) = match object.kind {
                ObjectKind::Sequence => match owner(&to).or_else(|| owner(&self.now)) {
                    Some(table) => (ObjectKind::Relation(RelationKind::Table), table),
                    None => (object.kind, object.name.clone()),
                },
                ObjectKind::Type(_) => (object.kind, object.name.clone()),
                ObjectKind::Schema => continue,
                kind if kind.is_part() => (
                    ObjectKind::Relation(RelationKind::Table),
                    object.name.clone(),
                ),
                _ => (object.kind, object.name.clone()),
            };
            let renamed = renames.objects.iter().find(|(old, _)| old.name == name);
            let name = renamed.map_or(name, |(_, now)| now.clone());
            // Views are only made again for the sake of a table.
            if all.contains(&name) || kind == ObjectKind::Sequence {
                let entry = found.entry(name).or_insert((kind, Vec::new()));
                entry.1.push(&step.step.sql);
            }
        }
        let exists = |name: &ObjectName| {
            let schema = self.now.schema(&name.schema);
            schema.is_some_and(|schema| {
                schema.relation(&name.name).is_some()
                    || schema.data_type(&name.name).is_some()
                    || schema.sequence(&name.name).is_some()
            })
        };
        let mut differences: Vec<Difference> = found
            .into_iter()
            .map(|(name, (kind, sql))| {
                let was = was(&name);
                let state = match was.is_some() || exists(&name) {
                    true => State::Different,
                    false => State::Missing,
                };
                let kind = match self.model.catalog.relation(&name) {
                    Some(table) => ObjectKind::Relation(table.kind),
                    None => kind,
                };
                Difference {
                    object: ObjectRef::new(kind, name),
                    was,
                    state,
                    sql: sql.iter().map(|sql| format!("{sql};\n")).collect(),
                }
            })
            .collect();
        for schema in &self.model.catalog.schemas {
            let Some(schema) = self.now.schema(&schema.name) else {
                continue;
            };
            for table in schema.relations.iter().filter(|table| is_table(table)) {
                let name = ObjectName::new(schema.name.clone(), table.name.clone());
                let is_renamed = renames.objects.iter().any(|(old, _)| old.name == name);
                if table.extension.is_none() && !all.contains(&name) && !is_renamed {
                    let object = ObjectRef::new(ObjectKind::Relation(table.kind), name);
                    let sql = format!("{};\n", self.ddl.drop(&object));
                    differences.push(Difference {
                        object,
                        was: None,
                        state: State::Extra,
                        sql,
                    });
                }
            }
        }
        differences.sort_by(|a, b| a.object.name.cmp(&b.object.name));
        differences
    }

    /// What the database has to call by another name, if these are chosen.
    /// The names of those that it has already changed don't count.
    fn renames(&self, chosen: &BTreeSet<ObjectName>) -> Renames {
        let known = &self.model.renames;
        let mut renames = Renames::default();
        for (object, now) in &known.objects {
            if chosen.contains(now)
                && self.now.relation(&object.name).is_some()
                && self.now.relation(now).is_none()
                && self.model.catalog.relation(&object.name).is_none()
            {
                renames.objects.push((object.clone(), now.clone()));
            }
        }
        for (first, old, column) in &known.columns {
            let now = super::new_name(known, first);
            let is_renamed = renames.objects.iter().any(|(old, _)| old.name == *first);
            let there = if is_renamed { first } else { &now };
            let Some(table) = self.now.relation(there).filter(|_| chosen.contains(&now)) else {
                continue;
            };
            let model = self.model.catalog.relation(&now);
            if table.column(old).is_some()
                && table.column(column).is_none()
                && model.is_some_and(|model| {
                    model.column(old).is_none() && model.column(column).is_some()
                })
            {
                let rename = (there.clone(), old.clone(), column.clone());
                renames.columns.push(rename);
            }
        }
        renames
    }

    /// The database with these of the model, and with what they need.
    fn target(&self, chosen: &BTreeSet<ObjectName>) -> (Catalog, Renames) {
        let chosen = self.with_needed(chosen);
        let renames = self.renames(&chosen);
        let mut to = self.ddl.rename(&self.now, &renames);
        let model = &self.model.catalog;
        let (types, sequences) = needed(model, &chosen);
        for own in &model.schemas {
            let of = |name: &str| ObjectName::new(own.name.clone(), name);
            let mut schema = match to.schema(&own.name) {
                Some(schema) => (**schema).clone(),
                None => super::empty_schema(&own.name),
            };
            // Gone from the model, or never there.
            schema.relations.retain(|table| {
                let name = of(&table.name);
                !(chosen.contains(&name) && is_table(table) && model.relation(&name).is_none())
            });
            let tables = own
                .relations
                .iter()
                .filter(|t| chosen.contains(&of(&t.name)));
            let tables: Vec<Relation> = tables
                .map(|table| match schema.relation(&table.name) {
                    Some(there) => settled(table, there),
                    None => table.clone(),
                })
                .collect();
            let new_types = own.types.iter().filter(|one| {
                let name = of(&one.name);
                chosen.contains(&name) || types.contains(&name)
            });
            let new_types: Vec<DataType> = new_types
                .map(|one| match schema.data_type(&one.name) {
                    Some(there) => DataType {
                        id: there.id,
                        owner: there.owner.clone(),
                        privileges: there.privileges.clone(),
                        depends_on: there.depends_on.clone(),
                        ..one.clone()
                    },
                    None => one.clone(),
                })
                .collect();
            let is_owned = |sequence: &Sequence| {
                let owner = sequence.owned_by.as_ref();
                owner.is_some_and(|(table, _)| chosen.contains(table))
            };
            let new_sequences: Vec<Sequence> = own
                .sequences
                .iter()
                .filter(|one| sequences.contains(&of(&one.name)) || is_owned(one))
                .map(|one| match schema.sequence(&one.name) {
                    Some(there) => Sequence {
                        id: there.id,
                        owner: there.owner.clone(),
                        privileges: there.privileges.clone(),
                        unlogged: there.unlogged,
                        ..one.clone()
                    },
                    None => one.clone(),
                })
                .collect();
            // Those of identity columns that the model says nothing about stay
            // as long as their columns count.
            schema.sequences.retain(|sequence| {
                if !is_owned(sequence) {
                    return true;
                }
                let Some((table, column)) = &sequence.owned_by else {
                    return true;
                };
                let table = model.relation(table);
                let column = table.and_then(|table| table.column(column));
                sequence.identity
                    && column.is_some_and(|column| {
                        matches!(
                            column.generated,
                            Generated::IdentityAlways | Generated::IdentityByDefault
                        )
                    })
                    && !new_sequences
                        .iter()
                        .any(|new| new.owned_by == sequence.owned_by)
            });
            replace(&mut schema.relations, tables, |one| &one.name);
            replace(&mut schema.types, new_types, |one| &one.name);
            replace(&mut schema.sequences, new_sequences, |one| &one.name);
            let is_known = to.schema(&own.name).is_some();
            if is_known || !schema.relations.is_empty() || !schema.types.is_empty() {
                put(&mut to, schema);
            }
        }
        (to, renames)
    }

    /// With the tables of the model that the chosen ones can't be created
    /// without.
    fn with_needed(&self, chosen: &BTreeSet<ObjectName>) -> BTreeSet<ObjectName> {
        let mut all = chosen.clone();
        let mut open: Vec<ObjectName> = chosen.iter().cloned().collect();
        while let Some(name) = open.pop() {
            let Some(table) = self.model.catalog.relation(&name) else {
                continue;
            };
            let keys = table.foreign_keys.iter().map(|key| &key.references);
            let parents = table.partition_of.iter().map(|of| &of.parent);
            for other in keys.chain(parents).chain(&table.inherits) {
                let is_missing = self.now.relation(other).is_none()
                    && self.model.catalog.relation(other).is_some();
                if is_missing && all.insert(other.clone()) {
                    open.push(other.clone());
                }
            }
        }
        all
    }

    fn alter(&self, to: &Catalog, renames: &Renames) -> Plan {
        let options = ChangeOptions {
            include: Options {
                owners: false,
                privileges: false,
                comments: true,
            },
            major: self.major,
            ..ChangeOptions::default()
        };
        let plan = self.ddl.alter(Change {
            from: &self.now,
            to,
            renames,
            options: &options,
        });
        plan.unwrap_or_default()
    }

    /// Changes the database so that these are as in the model.
    pub fn plan(&self, chosen: &BTreeSet<ObjectName>) -> Plan {
        let (to, renames) = self.target(chosen);
        self.alter(&to, &renames)
    }

    /// What has to be as it was when a [`plan`](Self::plan) runs. Others may go
    /// on changing schemas that it has nothing to do with.
    pub fn baseline(&self, plan: &Plan) -> Baseline {
        let own = self.model.catalog.schemas.iter();
        let mut names: BTreeSet<String> = own.map(|schema| schema.name.clone()).collect();
        let objects = plan.steps.iter().map(|step| &step.step.object);
        names.extend(objects.map(|object| object.name.schema.clone()));
        let mut now = self.now.clone();
        now.schemas.retain(|schema| names.contains(&schema.name));
        // Roles and the like may have been read along.
        now.server = None;
        Baseline {
            what: Introspect {
                schemas: Schemas::Named(names.into_iter().collect()),
                definitions: true,
                ..Introspect::default()
            },
            catalog: Arc::new(now),
        }
    }

    /// The database with the name that the schema has in the model.
    fn now_as_in_model(&self) -> Catalog {
        let mut now = self.now.clone();
        if let Some((own, there)) = &self.schema {
            // Another schema could have that name already.
            now.schemas.retain(|schema| schema.name != *own);
            now = rename_schema(self.ddl, &now, there, own);
        }
        now
    }

    /// What the model calls something of the database.
    fn own(&self, name: &ObjectName) -> ObjectName {
        match &self.schema {
            Some((own, there)) if name.schema == *there => {
                ObjectName::new(own.clone(), name.name.clone())
            }
            _ => name.clone(),
        }
    }

    /// After these were brought into the database, `model` takes over how it
    /// writes them. See [`Model::settle`].
    pub fn settle(&self, model: &Model, tables: &BTreeSet<ObjectName>) -> Model {
        let tables = tables.iter().map(|name| self.own(name)).collect();
        let mut model = model.clone();
        model.settle(&self.now_as_in_model(), &tables);
        model
    }

    /// `model` with these as the database has them.
    pub fn take(&self, model: &Model, chosen: &BTreeSet<ObjectName>) -> Model {
        let now = self.now_as_in_model();
        let own = |name: &ObjectName| self.own(name);
        let mut model = model.clone();
        // What has another name there gets it back, also where others refer
        // to it.
        let renames = self.renames(chosen);
        let mut undo = Renames::default();
        for (object, name) in &renames.objects {
            let (was, name) = (own(&object.name), own(name));
            let object = ObjectRef {
                name: name.clone(),
                ..object.clone()
            };
            undo.objects.push((object, was));
        }
        for (table, old, column) in &renames.columns {
            let mut objects = renames.objects.iter();
            let renamed = objects.find(|(object, _)| object.name == *table);
            let table = own(renamed.map_or(table, |(_, name)| name));
            undo.columns.push((table, column.clone(), old.clone()));
        }
        model.catalog = self.ddl.rename(&model.catalog, &undo);
        let known = model.renames.clone();
        let is_undone = |name: &ObjectName| undo.objects.iter().any(|(now, _)| now.name == *name);
        (model.renames.columns).retain(|(table, ..)| !is_undone(&super::new_name(&known, table)));
        model.renames.objects.retain(|(_, now)| !is_undone(now));
        for (now, was) in &undo.objects {
            model.look.rename(&now.name, was);
        }
        let mut wanted = BTreeSet::new();
        for difference in &self.differences {
            let name = &difference.object.name;
            if !chosen.contains(name) {
                continue;
            }
            match (&difference.was, difference.state) {
                (None, State::Missing) => {
                    // Without a table that uses it, nobody misses a type.
                    if let ObjectKind::Relation(_) = difference.object.kind {
                        model.remove(&BTreeSet::from([own(name)]));
                    }
                }
                (Some(was), _) => drop(wanted.insert(own(was))),
                (None, _) => drop(wanted.insert(own(name))),
            }
        }
        // Types that differ without any table of theirs being chosen.
        for schema in &now.schemas {
            let types = schema.types.iter().filter(|one| {
                wanted.contains(&ObjectName::new(schema.name.clone(), one.name.clone()))
            });
            let types: Vec<DataType> = types.map(super::bare_type).collect();
            if let Some(known) = model.catalog.schema(&schema.name)
                && !types.is_empty()
            {
                let mut known = (**known).clone();
                replace(&mut known.types, types, |one| &one.name);
                put(&mut model.catalog, known);
            }
        }
        model.take(&now, &wanted);
        model
    }
}

/// The catalog with this schema under a name that no other one there has.
fn rename_schema(ddl: &dyn DdlWriter, catalog: &Catalog, old: &str, new: &str) -> Catalog {
    let renames = Renames {
        objects: vec![(ObjectRef::schema(old), ObjectName::new(new, ""))],
        ..Renames::default()
    };
    let renamed = ddl.rename(catalog, &renames);
    let Some(schema) = renamed.schema(old) else {
        return renamed;
    };
    let mut renames = Renames::default();
    // Where a schema keeps its name for good, its tables move to another one.
    let relations = schema.relations.iter();
    let relations = relations.map(|one| (ObjectKind::Relation(one.kind), &one.name));
    let sequences = schema.sequences.iter();
    let sequences = sequences.map(|one| (ObjectKind::Sequence, &one.name));
    for (kind, name) in relations.chain(sequences) {
        let object = ObjectRef::new(kind, ObjectName::new(old, name.clone()));
        renames
            .objects
            .push((object, ObjectName::new(new, name.clone())));
    }
    let mut catalog = ddl.rename(catalog, &renames);
    let moved = catalog.schema(new).map(|there| Schema {
        name: new.to_owned(),
        relations: there.relations.clone(),
        sequences: there.sequences.clone(),
        ..(**schema).clone()
    });
    catalog.schemas.retain(|schema| schema.name != old);
    if let Some(moved) = moved {
        super::put(&mut catalog, moved);
    }
    catalog
}

/// The model with one of its schemas under another name.
fn with_schema(ddl: &dyn DdlWriter, model: &Model, from: &str, to: &str) -> Model {
    let moved = |name: &ObjectName| match name.schema == from {
        true => ObjectName::new(to, name.name.clone()),
        false => name.clone(),
    };
    let objects = model.renames.objects.iter().map(|(object, now)| {
        let object = ObjectRef {
            name: moved(&object.name),
            ..object.clone()
        };
        (object, moved(now))
    });
    let columns = model.renames.columns.iter();
    Model {
        catalog: rename_schema(ddl, &model.catalog, from, to),
        renames: Renames {
            objects: objects.collect(),
            columns: columns
                .map(|(table, old, now)| (moved(table), old.clone(), now.clone()))
                .collect(),
            labels: model.renames.labels.clone(),
        },
        ..model.clone()
    }
}

/// A table as planned, with everything that a model says nothing about as the
/// database has it.
fn settled(table: &Relation, there: &Relation) -> Relation {
    let columns = table.columns.iter().map(|column| {
        let Some(there) = there.column(&column.name) else {
            return column.clone();
        };
        Column {
            number: there.number,
            type_id: there.type_id,
            category: there.category,
            not_null: there.not_null.clone().filter(|_| !column.nullable),
            storage: there.storage.clone(),
            compression: there.compression.clone(),
            statistics: there.statistics,
            options: there.options.clone(),
            foreign_options: there.foreign_options.clone(),
            privileges: there.privileges.clone(),
            ..column.clone()
        }
    });
    // The server has made up names for what has none.
    let mut constraints = table.constraints.clone();
    let known: BTreeSet<String> = constraints.iter().map(|one| one.name.clone()).collect();
    for one in constraints.iter_mut().filter(|one| one.name.is_empty()) {
        let same = |other: &&Constraint| {
            let bare = Constraint {
                name: String::new(),
                definition: one.definition.clone(),
                ..(*other).clone()
            };
            !known.contains(&other.name)
                && bare == *one
                && (is_key(one) || other.definition == one.definition)
        };
        if let Some(other) = there.constraints.iter().find(same) {
            *one = other.clone();
        }
    }
    let mut foreign_keys = table.foreign_keys.clone();
    let known: BTreeSet<String> = foreign_keys.iter().map(|one| one.name.clone()).collect();
    for one in foreign_keys.iter_mut().filter(|one| one.name.is_empty()) {
        let same = |other: &&ForeignKey| {
            let bare = ForeignKey {
                name: String::new(),
                definition: one.definition.clone(),
                ..(*other).clone()
            };
            !known.contains(&other.name) && bare == *one
        };
        if let Some(other) = there.foreign_keys.iter().find(same) {
            *one = other.clone();
        }
    }
    let mut indexes: Vec<Index> = table.indexes.clone();
    for index in &mut indexes {
        if let Some(there) = there.indexes.iter().find(|other| other.name == index.name) {
            index.id = there.id;
        }
    }
    // Those of keys belong to them, and a model leaves them out.
    let is_kept =
        |index: &&Index| index.constraint && constraints.iter().any(|one| one.name == index.name);
    indexes.extend(there.indexes.iter().filter(is_kept).cloned());
    indexes.sort_by(|a, b| a.name.cmp(&b.name));
    let bare = bare_relation(table);
    Relation {
        columns: columns.collect(),
        indexes,
        kind: bare.kind,
        comment: bare.comment,
        constraints,
        foreign_keys,
        policies: bare.policies,
        row_security: bare.row_security,
        force_row_security: bare.force_row_security,
        partition_key: bare.partition_key,
        partition_of: bare.partition_of,
        partitions: bare.partitions,
        unlogged: bare.unlogged,
        inherits: bare.inherits,
        options: bare.options,
        of_type: bare.of_type,
        ..there.clone()
    }
}

fn is_key(constraint: &Constraint) -> bool {
    matches!(
        constraint.kind,
        ConstraintKind::PrimaryKey | ConstraintKind::Unique
    )
}
