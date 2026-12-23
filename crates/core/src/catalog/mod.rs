//! What a database contains, in one form for every driver and every feature.
//!
//! A [`Catalog`] is an immutable snapshot. Schemas sit behind an `Arc`, so
//! that [`Catalog::merge`] can replace a few of them cheaply while others keep
//! using the old snapshot. Everything can be serialized. Lists are sorted by
//! name, except where the order means something, as with columns.

mod objects;
mod relation;

use std::{fmt, sync::Arc};

use serde::{Deserialize, Serialize};

pub use objects::*;
pub use relation::*;

/// Which parts of the catalog to read. The list of schemas always comes along.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Introspect {
    pub schemas: Schemas,
    /// Also read databases, roles, and extensions.
    pub server_objects: bool,
    /// Also read the source text of views and routines, which can be large.
    pub definitions: bool,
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
}

impl Schema {
    pub fn relation(&self, name: &str) -> Option<&Relation> {
        by_name(&self.relations, name, |relation| &relation.name)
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
    Type(DataTypeKind),
    Extension,
    Role,
    Database,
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
