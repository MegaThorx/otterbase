use crate::{Password, catalog::ObjectName};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Roles {
    /// Sorted by name.
    pub roles: Vec<RoleDetails>,
    /// The one we are connected as.
    pub current: String,
    pub is_superuser: bool,
    /// Whether the current one may create others.
    pub can_create: bool,
    /// Why there are fewer than one would think.
    pub note: Option<String>,
}

/// A user, or a group of them.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleDetails {
    pub name: String,
    pub can_login: bool,
    /// It can't be made into one that may log in, nor be renamed.
    pub is_group: bool,
    /// We may only change its password, as it is ourselves.
    pub is_limited: bool,
    pub superuser: bool,
    pub create_databases: bool,
    pub create_roles: bool,
    pub inherits: bool,
    pub replication: bool,
    pub bypasses_policies: bool,
    pub connection_limit: Option<u32>,
    /// When its password stops working, as the server wrote it.
    pub valid_until: Option<String>,
    pub comment: Option<String>,
    pub member_of: Vec<Membership>,
    /// Comes with the server, so it can't be changed.
    pub is_system: bool,
    pub password: PasswordState,
    /// Anything else worth knowing about how it logs in.
    pub notes: Vec<String>,
}

impl Default for RoleDetails {
    fn default() -> Self {
        Self {
            name: String::new(),
            can_login: true,
            is_group: false,
            is_limited: false,
            superuser: false,
            create_databases: false,
            create_roles: false,
            inherits: true,
            replication: false,
            bypasses_policies: false,
            connection_limit: None,
            valid_until: None,
            comment: None,
            member_of: Vec::new(),
            is_system: false,
            password: PasswordState::Unknown,
            notes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Membership {
    /// The group.
    pub role: String,
    /// May add others to it.
    pub admin: bool,
    /// Has its privileges without asking for them. `None` if the server only
    /// has one setting for all groups.
    pub inherit: Option<bool>,
    /// May become it. `None` as above.
    pub set: Option<bool>,
    /// Who added it, if the server cares.
    pub grantors: Vec<String>,
}

/// What is known about a password, which is never the password itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PasswordState {
    /// Only administrators may know.
    #[default]
    Unknown,
    None,
    Set,
    /// Kept in a way that is easy to break.
    Weak,
}

#[derive(Debug, Clone, Default)]
pub enum PasswordChange {
    #[default]
    Keep,
    Set(Password),
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Grantee {
    Role(String),
    /// Every role there is, also future ones.
    Everyone,
}

/// What a role has in one database, which keeps it from being dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tie {
    /// `None` for what belongs to the whole server, such as databases.
    pub database: Option<String>,
    pub owns: u64,
    pub granted: u64,
    /// It is the database we are connected to.
    pub is_here: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GrantKind {
    /// All databases with all that is in them, also future ones.
    Everywhere,
    /// Looking after the server.
    ServerItself,
    Database,
    Schema,
    /// Also views.
    Table,
    Column,
    Sequence,
    /// Functions, and also procedures where they aren't told apart.
    Routine,
    Procedure,
    Type,
    Language,
    ForeignWrapper,
    ForeignServer,
    Tablespace,
    /// What somebody creates later. The name of such an object is its future
    /// owner, and its schema is empty for all schemas.
    FutureTables,
    FutureSequences,
    FutureRoutines,
    FutureTypes,
    FutureSchemas,
}

impl GrantKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Everywhere => "Everywhere",
            Self::ServerItself => "Server",
            Self::Procedure => "Procedure",
            Self::Database => "Database",
            Self::Schema => "Schema",
            Self::Table => "Table or view",
            Self::Column => "Column",
            Self::Sequence => "Sequence",
            Self::Routine => "Function",
            Self::Type => "Type",
            Self::Language => "Language",
            Self::ForeignWrapper => "Foreign data wrapper",
            Self::ForeignServer => "Foreign server",
            Self::Tablespace => "Tablespace",
            Self::FutureTables => "Future tables",
            Self::FutureSequences => "Future sequences",
            Self::FutureRoutines => "Future functions",
            Self::FutureTypes => "Future types",
            Self::FutureSchemas => "Future schemas",
        }
    }

    /// Whether there is only one such thing, which is always worth a look.
    pub fn is_whole(self) -> bool {
        matches!(self, Self::Everywhere | Self::ServerItself)
    }

    /// Whether it is about what will be created later.
    pub fn is_future(self) -> bool {
        self >= Self::FutureTables
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GrantObject {
    pub kind: GrantKind,
    pub name: ObjectName,
    /// The types of a function's arguments, the name of a column, or what is
    /// special about a schema.
    pub detail: Option<String>,
}

impl GrantObject {
    pub fn title(&self) -> String {
        match (self.kind, &self.detail) {
            (kind, _) if kind.is_future() => {
                let place = match self.name.schema.as_str() {
                    "" => String::new(),
                    schema => format!(" in {schema}"),
                };
                format!("created by {}{place}", self.name.name)
            }
            (GrantKind::Everywhere, _) => "every database".to_owned(),
            (GrantKind::ServerItself, _) => "the server".to_owned(),
            (GrantKind::Schema, Some(detail)) => format!("{} ({detail})", self.name),
            (GrantKind::Routine, Some(arguments)) => format!("{}({arguments})", self.name),
            (_, Some(detail)) => format!("{}.{detail}", self.name),
            (_, None) => self.name.to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Grants {
    pub grants: Vec<Grant>,
    /// There are more than were read.
    pub is_cut: bool,
    /// Privileges that only the server itself can list.
    pub offered: Vec<(GrantKind, Vec<String>)>,
    /// What the grants alone don't tell.
    pub notes: Vec<String>,
}

/// What a role may do with one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub object: GrantObject,
    /// The name of each, and whether the role may pass it on.
    pub privileges: Vec<(String, bool)>,
    /// It owns the object, and so can give itself any privilege.
    pub is_owner: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantChange {
    pub object: GrantObject,
    pub privilege: String,
    pub action: GrantAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GrantAction {
    Revoke,
    /// Only the right to pass it on.
    RevokeOption,
    Grant,
    /// With the right to pass it on.
    GrantWithOption,
}
