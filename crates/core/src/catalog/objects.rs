use serde::{Deserialize, Serialize};

use super::{ObjectName, ObjectRef};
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
    /// What the session was set to when it was created, if it keeps that, such
    /// as `sql_mode=ANSI_QUOTES`.
    pub settings: Vec<String>,
    pub privileges: Privileges,
    /// The extension it came with.
    pub extension: Option<String>,
    /// What has to exist before it, if definitions were asked for.
    pub depends_on: Vec<ObjectRef>,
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
    /// Counts for an identity column, which it is a part of.
    pub identity: bool,
    pub unlogged: bool,
    pub privileges: Privileges,
    pub extension: Option<String>,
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
    /// What the session was set to when it was created, such as
    /// `time_zone=SYSTEM`.
    pub settings: Vec<String>,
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
    /// What a type of another kind consists of, such as `SUBTYPE = date`.
    pub parts: Vec<String>,
    pub privileges: Privileges,
    pub extension: Option<String>,
    /// What has to exist before it, if definitions were asked for.
    pub depends_on: Vec<ObjectRef>,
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
#[serde(default)]
pub struct Field {
    pub name: String,
    pub type_name: String,
    pub category: TypeCategory,
    /// Only set if it differs from the default of the type.
    pub collation: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Domain {
    pub base_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    /// Name and definition, such as `CHECK (VALUE > 0)`.
    pub checks: Vec<(String, String)>,
    /// Only set if it differs from the default of the type.
    pub collation: Option<String>,
}

/// What doesn't belong to a schema.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerObjects {
    pub databases: Vec<Database>,
    pub extensions: Vec<Extension>,
    /// Those that could be installed, with their newest version.
    pub available_extensions: Vec<Extension>,
    pub roles: Vec<Role>,
    pub foreign_servers: Vec<ForeignServer>,
    pub publications: Vec<Publication>,
    /// The database that was read.
    pub current_database: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Database {
    pub name: String,
    pub owner: String,
    pub encoding: String,
    pub comment: Option<String>,
    /// Such as `LC_COLLATE` and `C`, as it was created with.
    pub locale: Vec<(String, String)>,
    pub tablespace: Option<String>,
    pub connection_limit: Option<u32>,
    /// Such as `work_mem=64MB`.
    pub settings: Vec<String>,
    pub privileges: Privileges,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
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
    /// Came with the server, such as `pg_monitor`.
    pub system: bool,
    pub can_login: bool,
    pub superuser: bool,
    pub create_databases: bool,
    pub create_roles: bool,
    pub inherits: bool,
    pub replication: bool,
    pub bypasses_policies: bool,
    pub connection_limit: Option<u32>,
    pub member_of: Vec<String>,
    /// The same roles as in `member_of`, with the details.
    pub memberships: Vec<Membership>,
    /// When its password stops working.
    pub valid_until: Option<String>,
    /// Such as `work_mem=64MB`.
    pub settings: Vec<String>,
    pub comment: Option<String>,
    /// What it may do on the whole server, beyond the fields above.
    pub privileges: Privileges,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Membership {
    pub role: String,
    /// May let others in.
    pub admin: bool,
    /// Has the role's rights without switching to it. `None` if the server
    /// decides that for each role as a whole.
    pub inherit: Option<bool>,
    /// May switch to the role.
    pub set: Option<bool>,
}

/// Another server that foreign tables read from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ForeignServer {
    pub name: String,
    pub owner: String,
    pub wrapper: String,
    pub server_type: Option<String>,
    pub version: Option<String>,
    pub options: Vec<String>,
    pub comment: Option<String>,
    pub privileges: Privileges,
}

/// Changes offered to other servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Publication {
    pub name: String,
    pub owner: String,
    pub all_tables: bool,
    /// Ready to be written after `FOR`, such as `TABLE shop.orders (id)`.
    pub contents: Vec<String>,
    /// Such as `insert`.
    pub operations: Vec<String>,
    pub via_root: bool,
    pub comment: Option<String>,
}

/// Who may do what with an object, as far as it differs from what the owner
/// and everybody may do anyway.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Privileges {
    pub granted: Vec<Grant>,
    /// What was taken away that is there by default.
    pub revoked: Vec<Grant>,
    /// The server doesn't let this user see them, so there can be more.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

impl Privileges {
    pub fn is_empty(&self) -> bool {
        self.granted.is_empty() && self.revoked.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default)]
pub struct Grant {
    /// `None` for everybody.
    pub role: Option<String>,
    /// Such as `SELECT`.
    pub privilege: String,
    /// May hand it on.
    pub grantable: bool,
}

/// Rights that new objects of a schema get by themselves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultPrivileges {
    /// Whose new objects.
    pub role: String,
    /// Such as `TABLES`.
    pub objects: String,
    pub privileges: Privileges,
}
