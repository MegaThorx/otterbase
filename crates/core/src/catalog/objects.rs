use serde::{Deserialize, Serialize};

use super::ObjectName;
use crate::TypeCategory;

/// A function or procedure.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routine {
    pub id: u32,
    pub name: String,
    pub kind: RoutineKind,
    pub owner: String,
    /// With names, modes, and defaults, as in its declaration.
    pub arguments: String,
    /// Only the types, which tells apart routines of the same name.
    pub signature: String,
    pub returns: Option<String>,
    pub language: String,
    pub comment: Option<String>,
    /// The whole `CREATE` statement, if definitions were asked for.
    pub definition: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RoutineKind {
    #[default]
    Function,
    Procedure,
    Aggregate,
    Window,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sequence {
    pub id: u32,
    pub name: String,
    pub owner: String,
    pub type_name: String,
    pub start: i64,
    pub min: i64,
    pub max: i64,
    pub increment: i64,
    pub cache: i64,
    pub cycles: bool,
    /// The table and column it belongs to and is dropped with.
    pub owned_by: Option<(ObjectName, String)>,
    pub comment: Option<String>,
}

/// Statements that run at a certain time, or again and again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    pub name: String,
    pub owner: String,
    /// As it would be written in SQL, such as `EVERY 1 DAY`.
    pub schedule: String,
    pub enabled: bool,
    pub comment: Option<String>,
    /// The whole `CREATE EVENT` statement.
    pub definition: String,
}

/// A type somebody defined.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DataType {
    pub id: u32,
    pub name: String,
    pub owner: String,
    pub comment: Option<String>,
    pub kind: DataTypeKind,
    /// The labels of an enum, in their order.
    pub labels: Vec<String>,
    /// The fields of a composite type.
    pub fields: Vec<Field>,
    pub domain: Option<Domain>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DataTypeKind {
    #[default]
    Base,
    Enum,
    Composite,
    Domain,
    Range,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub type_name: String,
    pub category: TypeCategory,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Domain {
    pub base_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    /// Name and definition, such as `CHECK (VALUE > 0)`.
    pub checks: Vec<(String, String)>,
}

/// What doesn't belong to a schema.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerObjects {
    pub databases: Vec<Database>,
    pub extensions: Vec<Extension>,
    pub roles: Vec<Role>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Database {
    pub name: String,
    pub owner: String,
    pub encoding: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extension {
    pub name: String,
    pub version: String,
    pub schema: String,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Role {
    pub name: String,
    pub can_login: bool,
    pub superuser: bool,
    pub create_databases: bool,
    pub create_roles: bool,
    pub inherits: bool,
    pub replication: bool,
    pub bypasses_policies: bool,
    pub connection_limit: Option<u32>,
    pub member_of: Vec<String>,
}
