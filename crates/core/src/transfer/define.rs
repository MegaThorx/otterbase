//! What creates the tables of an export, so that its file works in an empty
//! database.

use std::sync::Arc;

use super::{Control, JobError};
use crate::{
    Connection,
    catalog::{
        Catalog, Introspect, ObjectKind, ObjectName, ObjectRef, RoutineKind, Schema, Schemas,
    },
    ddl::{DdlWriter, Options, Script, Step},
};

#[derive(Default)]
pub struct Definitions {
    /// Tables, and whatever they are made of.
    pub before: Script,
    /// What would get in the way of the rows, such as foreign keys and
    /// triggers.
    pub after: Script,
}

pub fn definitions(
    connection: &Connection,
    tables: &[ObjectName],
    control: &Control,
) -> Result<Definitions, JobError> {
    let dialect = connection.dialect();
    let Some(ddl) = dialect.ddl() else {
        return Err(JobError::invalid(
            "The definitions of tables aren't supported for this database.",
        ));
    };
    let mut schemas: Vec<_> = tables.iter().map(|table| table.schema.clone()).collect();
    schemas.sort_unstable();
    schemas.dedup();
    let mut catalog = Catalog::default();
    // A type from another schema needs a look there.
    loop {
        let found = connection.introspect(Introspect {
            schemas: Schemas::Named(schemas.clone()),
            definitions: true,
            ..Introspect::default()
        });
        let closed = |_| super::export::closed();
        catalog = catalog.merge(control.wait(found.recv())?.map_err(closed)??);
        let needed = needed(&catalog, tables);
        let missing = needed.iter().map(|object| &object.name.schema);
        let missing: Vec<_> = missing.filter(|name| !schemas.contains(name)).collect();
        let Some(next) = missing.first() else {
            return Ok(write(ddl, dialect, &catalog, &needed));
        };
        schemas.push((*next).clone());
    }
}

/// The tables with their partitions, sequences, types, and functions.
fn needed(catalog: &Catalog, tables: &[ObjectName]) -> Vec<ObjectRef> {
    let mut found: Vec<ObjectRef> = Vec::new();
    let mut open: Vec<ObjectRef> = Vec::new();
    let relation = |name: &ObjectName| {
        let relation = catalog.relation(name)?;
        let kind = ObjectKind::Relation(relation.kind);
        Some(ObjectRef::new(kind, name.clone()))
    };
    open.extend(tables.iter().filter_map(relation));
    while let Some(object) = open.pop() {
        if found.contains(&object) || catalog.is_system(&object) {
            continue;
        }
        let name = &object.name;
        if let Some(schema) = catalog.schema(&name.schema) {
            let needs = match object.kind {
                ObjectKind::Relation(_) => schema.relation(&name.name).map(|r| &r.depends_on),
                ObjectKind::Type(_) => schema.data_type(&name.name).map(|t| &t.depends_on),
                ObjectKind::Routine(_) => {
                    let signature = object.detail.as_deref().unwrap_or_default();
                    schema
                        .routine(object.kind, &name.name, signature)
                        .map(|r| &r.depends_on)
                }
                _ => None,
            };
            open.extend(needs.into_iter().flatten().cloned());
            if let Some(table) = schema.relation(&name.name)
                && matches!(object.kind, ObjectKind::Relation(_))
            {
                for trigger in &table.triggers {
                    let routine = catalog.schema(&trigger.function.schema);
                    let kind = ObjectKind::Routine(RoutineKind::Function);
                    let routine = routine.and_then(|s| s.routine(kind, &trigger.function.name, ""));
                    open.extend(
                        routine.map(|_| {
                            ObjectRef::new(kind, trigger.function.clone()).with_detail("")
                        }),
                    );
                }
                let partitions = schema.partitions(table);
                open.extend(partitions.filter_map(|partition| {
                    relation(&ObjectName::new(&schema.name, &partition.name))
                }));
            }
        }
        found.push(object);
    }
    found
}

fn write(
    ddl: &dyn DdlWriter,
    dialect: &dyn crate::Dialect,
    catalog: &Catalog,
    needed: &[ObjectRef],
) -> Definitions {
    let has = |schema: &str, name: &str, fits: fn(ObjectKind) -> bool| {
        let mut objects = needed.iter();
        objects.any(|o| fits(o.kind) && o.name.schema == schema && o.name.name == name)
    };
    let is_relation = |kind| matches!(kind, ObjectKind::Relation(_));
    let is_type = |kind| matches!(kind, ObjectKind::Type(_));
    let mut plain = Vec::new();
    let mut whole = Vec::new();
    let mut continued = Vec::new();
    for schema in &catalog.schemas {
        let name = &schema.name;
        let mut kept = Schema::clone(schema);
        kept.relations.retain(|r| has(name, &r.name, is_relation));
        kept.types.retain(|t| has(name, &t.name, is_type));
        kept.routines.retain(|routine| {
            let mut objects = needed.iter();
            objects.any(|o| {
                matches!(o.kind, ObjectKind::Routine(_))
                    && o.name.schema == *name
                    && o.name.name == routine.name
                    && o.detail.as_deref() == Some(&routine.signature)
            })
        });
        kept.sequences.retain(|sequence| {
            let owner = sequence.owned_by.as_ref();
            let owner = owner.filter(|(t, _)| has(&t.schema, &t.name, is_relation));
            continued.extend(owner.cloned());
            owner.is_some() || has(name, &sequence.name, |kind| kind == ObjectKind::Sequence)
        });
        let mut without = kept.clone();
        for relation in &mut without.relations {
            relation.foreign_keys.clear();
            relation.triggers.clear();
            relation.rules.clear();
            relation.policies.clear();
            relation.row_security = false;
            relation.force_row_security = false;
        }
        whole.push(Arc::new(kept));
        plain.push(Arc::new(without));
    }
    // Who owns what differs from one server to the next.
    let options = Options {
        owners: false,
        privileges: false,
        comments: true,
    };
    let script = |schemas| {
        let catalog = Catalog {
            schemas,
            server: None,
        };
        let mut script = ddl.create_all(&catalog, options);
        script
            .steps
            .retain(|step| step.object.kind != ObjectKind::Schema);
        script
    };
    let before = script(plain);
    let mut after = script(whole);
    after.steps.retain(|step| !before.steps.contains(step));
    let continued = continued.into_iter().filter_map(|(table, column)| {
        Some(Step {
            sql: dialect.continue_sequence(&table, &column)?,
            object: ObjectRef::new(ObjectKind::Sequence, table),
        })
    });
    after.steps.splice(0..0, continued);
    Definitions { before, after }
}
