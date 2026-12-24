//! The driver for SQLite, which is built in: version and extensions are those
//! of `libsqlite3-sys`.
//!
//! There is no server. Every session has a thread that owns its connection to
//! the file, see [`worker`]. Rows go through a [`pipe`] that makes the thread
//! wait, and a result that nobody reads on lets go of the file, so that
//! others can write.

mod admin;
mod backup;
mod client;
mod compare;
mod copy;
mod ddl;
mod definition;
mod dialect;
mod error;
mod grammar;
mod introspect;
mod keywords;
mod open;
mod pipe;
mod place;
mod run;
mod sizes;
mod split;
mod spool;
mod usages;
pub(crate) mod value;
mod vocabulary;
mod watch;
mod worker;

use std::{any::Any, sync::Arc};

use async_trait::async_trait;

use crate::{
    Access, ColumnInfo, ConnectError, ConnectionParams, Credentials, Dialect, Driver,
    DriverConnection, QueryError, Session,
    admin::Administration,
    catalog::{Catalog, Introspect, ObjectName, ObjectRef, RelationSize, Usage},
    client::ClientProgram,
    compare::Workbench,
    data::TableDetails,
    driver::Watcher,
    transport::{Target, Transport},
};

pub(crate) use backup::START;
pub use dialect::SqliteDialect;
pub(crate) use open::is_database;

pub struct Sqlite;

#[async_trait]
impl Driver for Sqlite {
    fn id(&self) -> &'static str {
        "sqlite"
    }

    fn name(&self) -> &'static str {
        "SQLite"
    }

    fn url_schemes(&self) -> &'static [&'static str] {
        &["sqlite", "sqlite3", "file"]
    }

    fn default_port(&self) -> Option<u16> {
        None
    }

    fn file_endings(&self) -> &'static [&'static str] {
        &place::ENDINGS
    }

    fn starts_file(&self, start: &[u8]) -> bool {
        backup::is_database(start)
    }

    fn create_file(&self, path: &str) -> Result<(), ConnectError> {
        open::create(path)
    }

    fn hold(
        &self,
        params: &ConnectionParams,
    ) -> Option<(ConnectionParams, Box<dyn Any + Send + Sync>)> {
        let (params, connection) = open::hold(params)?;
        Some((params, Box::new(connection)))
    }

    fn same_file(
        &self,
        params: &ConnectionParams,
        other: &ConnectionParams,
        schema: &str,
    ) -> Option<String> {
        // Databases in memory have names instead of files.
        fn files(params: &ConnectionParams) -> impl Iterator<Item = (&str, Option<&str>, &str)> {
            let memory = params.options.get(open::MEMORY_NAME).map(String::as_str);
            let attached = place::attached(params).map(|(name, file)| (name, None, file));
            std::iter::once(("main", memory, params.file.as_str())).chain(attached)
        }
        let (_, memory, file) =
            files(other).find(|(name, ..)| name.eq_ignore_ascii_case(schema))?;
        let found = files(params).find(|(_, own, path)| match (memory, own) {
            (None, None) => watch::is_same_file(file, path),
            (memory, own) => memory == *own,
        });
        found.map(|(name, ..)| name.to_owned())
    }

    fn dialect(&self) -> &'static dyn Dialect {
        &SqliteDialect
    }

    fn backup_tools(&self) -> Option<&'static dyn crate::transfer::BackupTools> {
        Some(&backup::SqliteTools)
    }

    fn default_schema(&self, _: &ConnectionParams) -> Option<String> {
        Some("main".into())
    }

    fn recognizes(&self, url: &str) -> bool {
        place::recognizes(url)
    }

    fn parse_url(&self, url: &str) -> Result<(ConnectionParams, Credentials), ConnectError> {
        place::parse(url)
    }

    fn targets(&self, _: &ConnectionParams) -> Vec<Target> {
        Vec::new()
    }

    async fn connect(
        &self,
        params: &ConnectionParams,
        _: &Access,
        _: Arc<dyn Transport>,
    ) -> Result<Box<dyn DriverConnection>, ConnectError> {
        Ok(Box::new(run::connect(params).await?))
    }

    fn client(&self) -> Option<&'static dyn ClientProgram> {
        Some(&client::Shell)
    }

    fn workbench(&self) -> Option<&'static dyn Workbench> {
        Some(&compare::SqliteWorkbench)
    }

    fn watcher(&self, params: &ConnectionParams) -> Option<Box<dyn Watcher>> {
        Some(Box::new(watch::FileWatcher::new(params)?))
    }

    fn administration(&self) -> Option<&'static dyn Administration> {
        Some(&admin::SqliteAdministration)
    }

    async fn introspect(
        &self,
        session: &Session,
        what: &Introspect,
    ) -> Result<Catalog, QueryError> {
        introspect::introspect(session, what).await
    }

    async fn sizes(
        &self,
        session: &Session,
        schema: &str,
        table: Option<&str>,
    ) -> Result<Vec<RelationSize>, QueryError> {
        sizes::sizes(session, schema, table).await
    }

    async fn usages(
        &self,
        session: &Session,
        object: &ObjectRef,
    ) -> Result<Vec<Usage>, QueryError> {
        usages::usages(session, object).await
    }

    /// No function changes anything, so the text says it all.
    async fn only_reads(&self, _: &Session, _: &str) -> bool {
        true
    }

    async fn describe_table(
        &self,
        session: &Session,
        table: &ObjectName,
    ) -> Result<Option<TableDetails>, QueryError> {
        introspect::describe_table(session, table).await
    }

    async fn resolve_columns(
        &self,
        session: &Session,
        columns: &mut [ColumnInfo],
    ) -> Result<(), QueryError> {
        introspect::resolve_columns(session, columns).await
    }
}
