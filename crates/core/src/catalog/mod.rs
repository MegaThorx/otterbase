//! What a database contains, in one form for every driver and every feature.
//!
//! A [`Catalog`] is an immutable snapshot. Schemas sit behind an `Arc`, so
//! that [`Catalog::merge`] can replace a few of them cheaply while others keep
//! using the old snapshot. Everything can be serialized. Lists are sorted by
//! name, except where the order means something, as with columns.

mod links;
mod objects;
mod relation;
mod search;
mod sizes;
mod usages;

use std::{fmt, sync::Arc};

use serde::{Deserialize, Serialize};

pub use links::*;
pub use objects::*;
pub use relation::*;
pub use search::*;
pub use sizes::*;
pub use usages::*;

/// Which parts of the catalog to read. The list of schemas always comes along.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Introspect {
    pub schemas: Schemas,
    /// Also read databases, roles, and extensions.
    pub server_objects: bool,
    /// Also read the source text of views and routines, which can be large,
    /// and what depends on what. DDL needs both.
    pub definitions: bool,
    /// Of the schemas, only read this object and what its DDL needs. Such a
    /// catalog is for looking at that object: don't merge it into another.
    pub only: Option<ObjectRef>,
    /// Together with `only`: also read everything that depends on that object,
    /// directly or through others, so that a [`Change`](crate::ddl::Change)
    /// can deal with it.
    pub dependents: bool,
    /// Together with `dependents`: also routines, triggers, and events whose
    /// text names the object, for servers that don't look into those.
    pub mentions: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Schemas {
    /// Only their names.
    #[default]
    None,
    /// All but the database's own.
    User,
    Named(Vec<String>),
}

impl Introspect {
    pub fn schema(name: impl Into<String>) -> Self {
        Self {
            schemas: Schemas::Named(vec![name.into()]),
            ..Self::default()
        }
    }

    /// One object with everything that its DDL needs.
    pub fn object(object: &ObjectRef) -> Self {
        let in_schema = object.kind.is_in_schema();
        Self {
            schemas: match in_schema || object.kind == ObjectKind::Schema {
                true => Schemas::Named(vec![object.name.schema.clone()]),
                false => Schemas::None,
            },
            server_objects: !in_schema,
            definitions: true,
            only: in_schema.then(|| object.clone()),
            dependents: false,
            mentions: false,
        }
    }

    /// One object with everything that a change of it can affect.
    pub fn with_dependents(object: &ObjectRef) -> Self {
        // The server looks after all that uses a schema. If more were read,
        // whatever others do anywhere would look like a change of it.
        if object.kind == ObjectKind::Schema {
            return Self {
                server_objects: false,
                ..Self::object(object)
            };
        }
        Self {
            schemas: Schemas::User,
            dependents: true,
            ..Self::object(object)
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Catalog {
    pub schemas: Vec<Arc<Schema>>,
    /// Set if [`Introspect::server_objects`] was asked for.
    pub server: Option<Arc<ServerObjects>>,
}

impl Catalog {
    pub fn schema(&self, name: &str) -> Option<&Arc<Schema>> {
        by_name(&self.schemas, name, |schema| &schema.name)
    }

    pub fn relation(&self, name: &ObjectName) -> Option<&Relation> {
        self.schema(&name.schema)?.relation(&name.name)
    }

    /// The relation a result column came from. See
    /// [`ColumnSource`](crate::ColumnSource).
    pub fn relation_by_id(&self, id: u32) -> Option<(&Schema, &Relation)> {
        if id == 0 {
            return None;
        }
        self.schemas.iter().find_map(|schema| {
            let relation = schema.relations.iter().find(|other| other.id == id)?;
            Some((&**schema, relation))
        })
    }

    /// Whether an object, or the one it is a part of, came with the server or
    /// with an extension.
    pub fn is_system(&self, object: &ObjectRef) -> bool {
        let name = &object.name.name;
        if object.kind == ObjectKind::Role {
            let mut roles = self.server.iter().flat_map(|server| &server.roles);
            return roles.any(|role| role.system && role.name == *name);
        }
        let Some(schema) = self.schema(&object.name.schema) else {
            return false;
        };
        let extension = match object.kind {
            ObjectKind::Schema => None,
            ObjectKind::Routine(_) => {
                let signature = object.detail.as_deref().unwrap_or_default();
                let routine = schema.routine(object.kind, name, signature);
                routine.and_then(|routine| routine.extension.as_ref())
            }
            ObjectKind::Sequence => schema.sequence(name).and_then(|s| s.extension.as_ref()),
            ObjectKind::Type(_) => schema.data_type(name).and_then(|t| t.extension.as_ref()),
            ObjectKind::Event => None,
            _ => schema.relation(name).and_then(|r| r.extension.as_ref()),
        };
        schema.system || extension.is_some()
    }

    /// This snapshot, brought up to date with a newer and possibly partial
    /// one. Schemas that are gone disappear; those the newer one didn't look
    /// into keep their contents.
    pub fn merge(&self, newer: Catalog) -> Catalog {
        let schemas = newer.schemas.into_iter().map(|schema| {
            let known = self.schema(&schema.name).filter(|known| known.loaded);
            match known {
                Some(known) if !schema.loaded => known.clone(),
                _ => schema,
            }
        });
        Catalog {
            schemas: schemas.collect(),
            server: newer.server.or_else(|| self.server.clone()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schema {
    pub id: u32,
    pub name: String,
    pub owner: String,
    pub comment: Option<String>,
    /// How texts in it are compared, if schemas have a say in that.
    pub collation: Option<String>,
    /// Belongs to the database itself, such as `pg_catalog`.
    pub system: bool,
    /// False if only the fields above are known.
    pub loaded: bool,
    pub relations: Vec<Relation>,
    pub routines: Vec<Routine>,
    pub sequences: Vec<Sequence>,
    pub types: Vec<DataType>,
    /// What the server runs by the clock.
    pub events: Vec<Event>,
    pub privileges: Privileges,
    pub default_privileges: Vec<DefaultPrivileges>,
    /// The extension it came with.
    pub extension: Option<String>,
}

impl Schema {
    pub fn relation(&self, name: &str) -> Option<&Relation> {
        by_name(&self.relations, name, |relation| &relation.name)
    }

    pub fn sequence(&self, name: &str) -> Option<&Sequence> {
        by_name(&self.sequences, name, |sequence| &sequence.name)
    }

    pub fn data_type(&self, name: &str) -> Option<&DataType> {
        by_name(&self.types, name, |data_type| &data_type.name)
    }

    pub fn event(&self, name: &str) -> Option<&Event> {
        by_name(&self.events, name, |event| &event.name)
    }

    /// The routine with these argument types. In some databases a procedure can
    /// have everything in common with a function.
    pub fn routine(&self, kind: ObjectKind, name: &str, signature: &str) -> Option<&Routine> {
        self.routines.iter().find(|routine| {
            ObjectKind::Routine(routine.kind) == kind
                && routine.name == name
                && routine.signature == signature
        })
    }

    /// The partitions of a table, sorted by name.
    pub fn partitions<'a>(&'a self, table: &'a Relation) -> impl Iterator<Item = &'a Relation> {
        self.relations.iter().filter(move |other| {
            other.partition_of.as_ref().is_some_and(|partition| {
                partition.parent.name == table.name && partition.parent.schema == self.name
            })
        })
    }
}

/// The name of an object inside a schema. The schema is empty for databases
/// without schemas.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ObjectName {
    pub schema: String,
    pub name: String,
}

impl ObjectName {
    pub fn new(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            schema: schema.into(),
            name: name.into(),
        }
    }
}

/// For reading, not for SQL: names aren't quoted.
impl fmt::Display for ObjectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.schema.is_empty() {
            write!(f, "{}.", self.schema)?;
        }
        f.write_str(&self.name)
    }
}

/// Points at any object of a database, for trees, menus, and open documents.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObjectRef {
    pub kind: ObjectKind,
    /// The object, or the table it belongs to.
    pub name: ObjectName,
    /// The name of a part of a table, or the arguments of a routine, which
    /// tell apart routines of the same name.
    pub detail: Option<String>,
}

impl ObjectRef {
    pub fn new(kind: ObjectKind, name: ObjectName) -> Self {
        Self {
            kind,
            name,
            detail: None,
        }
    }

    /// A part of a table, such as a column, or a routine with its argument
    /// types.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn schema(name: impl Into<String>) -> Self {
        Self::new(ObjectKind::Schema, ObjectName::new(name, ""))
    }

    /// Something outside of any schema, such as a role.
    pub fn server(kind: ObjectKind, name: impl Into<String>) -> Self {
        Self::new(kind, ObjectName::new("", name))
    }

    /// What people call it: the name of the part, or of the object.
    pub fn short_name(&self) -> &str {
        match (self.kind, &self.detail) {
            (ObjectKind::Schema, _) => &self.name.schema,
            (kind, Some(detail)) if kind.is_part() => detail,
            _ => &self.name.name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjectKind {
    Schema,
    Relation(RelationKind),
    Column,
    Constraint,
    ForeignKey,
    Index,
    Trigger,
    Policy,
    Routine(RoutineKind),
    Sequence,
    Event,
    Type(DataTypeKind),
    Extension,
    Role,
    Database,
    Rule,
    ForeignServer,
    Publication,
}

impl ObjectKind {
    /// Belongs to a table, and is named in [`ObjectRef::detail`].
    pub fn is_part(self) -> bool {
        matches!(
            self,
            Self::Column
                | Self::Constraint
                | Self::ForeignKey
                | Self::Index
                | Self::Trigger
                | Self::Policy
                | Self::Rule
        )
    }

    pub fn is_in_schema(self) -> bool {
        self.is_part()
            || matches!(
                self,
                Self::Relation(_) | Self::Routine(_) | Self::Sequence | Self::Event | Self::Type(_)
            )
    }

    /// In lower case, for the interface.
    pub fn label(self) -> &'static str {
        match self {
            Self::Schema => "schema",
            Self::Relation(RelationKind::Table) => "table",
            Self::Relation(RelationKind::PartitionedTable) => "partitioned table",
            Self::Relation(RelationKind::View) => "view",
            Self::Relation(RelationKind::MaterializedView) => "materialized view",
            Self::Relation(RelationKind::ForeignTable) => "foreign table",
            Self::Column => "column",
            Self::Constraint => "constraint",
            Self::ForeignKey => "foreign key",
            Self::Index => "index",
            Self::Trigger => "trigger",
            Self::Policy => "policy",
            Self::Rule => "rule",
            Self::Routine(RoutineKind::Function) => "function",
            Self::Routine(RoutineKind::Procedure) => "procedure",
            Self::Routine(RoutineKind::Aggregate) => "aggregate",
            Self::Routine(RoutineKind::Window) => "window function",
            Self::Sequence => "sequence",
            Self::Event => "event",
            Self::Type(DataTypeKind::Enum) => "enum",
            Self::Type(DataTypeKind::Domain) => "domain",
            Self::Type(DataTypeKind::Composite) => "composite type",
            Self::Type(DataTypeKind::Range) => "range type",
            Self::Type(DataTypeKind::Base) => "type",
            Self::Extension => "extension",
            Self::Role => "role",
            Self::Database => "database",
            Self::ForeignServer => "foreign server",
            Self::Publication => "publication",
        }
    }
}

fn by_name<'a, T>(items: &'a [T], name: &str, key: impl Fn(&T) -> &str) -> Option<&'a T> {
    let ix = items.binary_search_by(|item| key(item).cmp(name)).ok()?;
    items.get(ix)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(name: &str, relations: &[&str]) -> Arc<Schema> {
        let relations = relations.iter().map(|name| Relation {
            name: (*name).to_owned(),
            ..Relation::default()
        });
        Arc::new(Schema {
            name: name.to_owned(),
            loaded: true,
            relations: relations.collect(),
            ..Schema::default()
        })
    }

    fn unread(name: &str) -> Arc<Schema> {
        Arc::new(Schema {
            name: name.to_owned(),
            ..Schema::default()
        })
    }

    #[test]
    fn merging_keeps_what_was_not_read_again() {
        let old = Catalog {
            schemas: vec![schema("a", &["x"]), schema("b", &["x"]), schema("c", &[])],
            server: Some(Arc::default()),
        };
        let merged = old.merge(Catalog {
            schemas: vec![unread("a"), schema("b", &["y"]), unread("d")],
            server: None,
        });
        assert!(Arc::ptr_eq(&merged.schemas[0], &old.schemas[0]));
        assert!(merged.relation(&ObjectName::new("b", "y")).is_some());
        assert!(merged.relation(&ObjectName::new("b", "x")).is_none());
        assert!(merged.schema("c").is_none());
        assert!(!merged.schema("d").unwrap().loaded);
        assert!(merged.server.is_some());
    }

    #[test]
    fn survives_being_written_and_read() {
        let catalog = Catalog {
            schemas: vec![schema("a", &["x"])],
            server: None,
        };
        let json = serde_json::to_string(&catalog).unwrap();
        assert_eq!(serde_json::from_str::<Catalog>(&json).unwrap(), catalog);
    }
}
