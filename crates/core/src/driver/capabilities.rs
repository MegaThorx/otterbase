/// What a server supports. The interface shows and hides features based on
/// this, never on which database it is.
///
/// The default is nothing, so a new field is off until a driver turns it on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// Tables live in schemas inside a database.
    pub schemas: bool,
    /// A schema is what other servers call a database: statements reach every
    /// one of them from any connection.
    pub schemas_are_databases: bool,
    /// The server can be told to refuse writing on a session.
    pub read_only_sessions: bool,
    pub transactions: bool,
    /// `create`, `alter`, and `drop` can be rolled back.
    pub transactional_ddl: bool,
    pub explain: bool,
    /// A plan can tell how long each step took.
    pub measured_plans: bool,
    pub materialized_views: bool,
    pub partitions: bool,
    pub functions: bool,
    pub procedures: bool,
    pub triggers: bool,
    pub sequences: bool,
    pub enums: bool,
    pub domains: bool,
    pub extensions: bool,
    pub row_policies: bool,
    pub roles: bool,
    /// Loading and unloading rows in bulk.
    pub copy: bool,
    /// Listing and ending other sessions.
    pub sessions: bool,
    /// Numbers about what the server is busy with.
    pub monitoring: bool,
    /// Statistics about all statements it ran.
    pub statement_statistics: bool,
    /// Cleaning up tables and their indexes.
    pub maintenance: bool,
    /// How a database is set up can be looked at.
    pub settings: bool,
    /// Looking for a value in all tables.
    pub value_search: bool,
}
