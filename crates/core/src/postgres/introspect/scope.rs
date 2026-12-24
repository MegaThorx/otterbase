//! Which objects to read, as conditions for the queries.

use crate::{
    Dialect,
    catalog::{Introspect, ObjectKind, ObjectName, Schemas},
};

use super::queries::IS_SYSTEM;

/// Conditions by the kind of object. They can use `n` for the schema, and `c`,
/// `p`, or `t` for the object. Those of sequences also have `t`, the table a
/// sequence belongs to.
#[derive(Clone)]
pub(super) struct Scope {
    pub schemas: String,
    pub relations: String,
    pub routines: String,
    pub sequences: String,
    pub types: String,
    pub definitions: bool,
    /// The version of the server.
    pub major: u32,
}

impl Scope {
    /// One table or view, without its partitions or anything around it.
    pub fn table(name: &ObjectName, major: u32, dialect: &dyn Dialect) -> Self {
        let nothing = || "false".to_owned();
        Self {
            schemas: nothing(),
            relations: format!(
                "n.nspname = {} and c.relname = {}",
                dialect.quote_literal(&name.schema),
                dialect.quote_literal(&name.name)
            ),
            routines: nothing(),
            sequences: nothing(),
            types: nothing(),
            definitions: false,
            major,
        }
    }

    /// These objects, by the numbers that [`queries::dependents`] has found.
    ///
    /// [`queries::dependents`]: super::queries::dependents
    pub fn found(relations: &[u32], routines: &[u32], types: &[u32], major: u32) -> Self {
        let among = |column: &str, ids: &[u32]| {
            let ids: Vec<_> = ids.iter().map(u32::to_string).collect();
            format!("{column} = any('{{{}}}'::oid[])", ids.join(","))
        };
        Self {
            schemas: "false".to_owned(),
            relations: among("c.oid", relations),
            routines: among("p.oid", routines),
            // A sequence is one itself, or belongs to a table.
            sequences: format!(
                "({} or {})",
                among("c.oid", relations),
                among("t.oid", relations)
            ),
            types: among("t.oid", types),
            definitions: true,
            major,
        }
    }

    /// `None` if nothing inside of schemas is wanted.
    pub fn new(what: &Introspect, major: u32, dialect: &dyn Dialect) -> Option<Self> {
        let schemas = match &what.schemas {
            Schemas::None => return None,
            Schemas::Named(names) if names.is_empty() => return None,
            Schemas::Named(names) => {
                let names: Vec<_> = names
                    .iter()
                    .map(|name| dialect.quote_literal(name))
                    .collect();
                format!("n.nspname in ({})", names.join(", "))
            }
            Schemas::User => format!("not {IS_SYSTEM}"),
        };
        let mut scope = Self {
            relations: schemas.clone(),
            routines: schemas.clone(),
            sequences: schemas.clone(),
            types: schemas.clone(),
            schemas,
            definitions: what.definitions,
            major,
        };
        let Some(object) = &what.only else {
            return Some(scope);
        };
        let nothing = || "false".to_owned();
        let named = |column: &str| {
            let schema = dialect.quote_literal(&object.name.schema);
            let name = dialect.quote_literal(&object.name.name);
            format!("n.nspname = {schema} and {column} = {name}")
        };
        // The table, what it takes its columns from, and its partitions.
        let family = format!(
            "(with recursive me as (
               select me.oid from pg_catalog.pg_class me
               join pg_catalog.pg_namespace mn on mn.oid = me.relnamespace
               where mn.nspname = {} and me.relname = {}
             ), partitions as (
               select me.oid from me
               union all select i.inhrelid from partitions p
               join pg_catalog.pg_inherits i on i.inhparent = p.oid
               join pg_catalog.pg_class k on k.oid = i.inhrelid and k.relispartition
             )
             select p.oid from partitions p
             union all select i.inhparent from pg_catalog.pg_inherits i join me on me.oid = i.inhrelid)",
            dialect.quote_literal(&object.name.schema),
            dialect.quote_literal(&object.name.name),
        );
        scope.relations = nothing();
        scope.routines = nothing();
        scope.sequences = nothing();
        scope.types = nothing();
        match object.kind {
            ObjectKind::Routine(_) => {
                let signature = object.detail.as_deref().unwrap_or_default();
                scope.routines = format!(
                    "{} and oidvectortypes(p.proargtypes) = {}",
                    named("p.proname"),
                    dialect.quote_literal(signature)
                );
            }
            ObjectKind::Sequence => scope.sequences = named("c.relname"),
            ObjectKind::Type(_) => scope.types = named("t.typname"),
            ObjectKind::Relation(_) => {
                scope.relations = format!("c.oid in {family}");
                scope.sequences = format!("t.oid in {family}");
            }
            kind if kind.is_part() => {
                scope.relations = format!("c.oid in {family}");
                scope.sequences = format!("t.oid in {family}");
            }
            _ => {}
        }
        Some(scope)
    }
}
