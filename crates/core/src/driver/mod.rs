//! What a database has to provide to work in Otterbase.
//!
//! To add one: write a module with a type that implements [`Driver`], and list
//! it in [`ALL`]. Nothing in the interface names a particular database.

mod capabilities;

use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    ColumnInfo, ConnectError, ConnectionParams, Credentials, Password, QueryError,
    catalog::{Catalog, Introspect, ObjectRef, RelationSize, Usage},
    dialect::Dialect,
    postgres::Postgres,
    session::{Output, Session, Status},
};

pub use capabilities::Capabilities;

/// Every driver in this build.
pub const ALL: &[&dyn Driver] = &[
    &Postgres,
    //
];

/// The driver with this [`Driver::id`].
pub fn by_id(id: &str) -> Option<&'static dyn Driver> {
    ALL.iter().copied().find(|driver| driver.id() == id)
}

/// The driver for a database URL, judged by its scheme.
pub fn by_url(url: &str) -> Option<&'static dyn Driver> {
    let (scheme, _) = url.trim().split_once("://")?;
    ALL.iter()
        .copied()
        .find(|driver| driver.url_schemes().contains(&scheme))
}

#[async_trait]
pub trait Driver: Send + Sync + 'static {
    /// Written into saved connections, so it never changes.
    fn id(&self) -> &'static str;

    fn name(&self) -> &'static str;

    fn url_schemes(&self) -> &'static [&'static str];

    fn default_port(&self) -> u16;

    fn dialect(&self) -> &'static dyn Dialect;

    /// Splits a URL into what may be saved and what may not. An error must not
    /// quote the URL, which can hold a password.
    fn parse_url(&self, url: &str) -> Result<(ConnectionParams, Option<Password>), ConnectError>;

    /// Opens a connection through [`transport`](crate::transport). If
    /// `params.read_only` is set, the server must refuse to write on it.
    async fn connect(
        &self,
        params: &ConnectionParams,
        credentials: &Credentials,
    ) -> Result<Box<dyn DriverConnection>, ConnectError>;

    /// Reads the parts of the catalog that are asked for, in few and large
    /// queries.
    async fn introspect(&self, session: &Session, what: &Introspect)
    -> Result<Catalog, QueryError>;

    /// How much space the tables of a schema take up, sorted by name.
    async fn sizes(
        &self,
        session: &Session,
        schema: &str,
        table: Option<&str>,
    ) -> Result<Vec<RelationSize>, QueryError>;

    /// What in the database uses the object.
    async fn usages(&self, session: &Session, object: &ObjectRef)
    -> Result<Vec<Usage>, QueryError>;

    /// Fills in the names that a result's own description leaves out.
    async fn resolve_columns(
        &self,
        session: &Session,
        columns: &mut [ColumnInfo],
    ) -> Result<(), QueryError>;
}

/// An open connection. Only [`Session`] uses it, and only for one statement at
/// a time.
#[async_trait]
pub trait DriverConnection: Send {
    fn server(&self) -> &ServerInfo;

    /// Kept up to date by the connection for as long as it lives.
    fn status(&self) -> Arc<Status>;

    /// Runs one statement and delivers its rows. Returns only once the server
    /// is entirely done with it, including a cancel request, so that nothing
    /// can leak into the next statement.
    async fn run(&mut self, statement: &str, output: &mut Output) -> Result<Outcome, QueryError>;
}

/// How a statement ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Rows returned or changed.
    pub rows: u64,
    /// What the server says it did, such as `CREATE TABLE`.
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerInfo {
    /// As the server writes it, such as `18.1`.
    pub version: String,
    /// The first number of the version.
    pub major: u32,
    /// What this server can do, which may be less than its driver can.
    pub capabilities: Capabilities,
}
