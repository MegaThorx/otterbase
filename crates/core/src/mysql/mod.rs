//! The driver for MySQL and MariaDB.
//!
//! It speaks the text protocol itself. The ready-made clients either keep
//! their streams to themselves, so that no tunnel can carry them, or read a
//! result to its end when it is dropped. `mysql_common` provides the parts
//! that are easy to get wrong: the handshake and the login methods.

mod admin;
#[cfg(unix)]
mod client;
mod columns;
mod compare;
mod connect;
mod ddl;
mod dialect;
#[cfg(unix)]
mod door;
mod examine;
mod functions;
mod grammar;
mod introspect;
mod keywords;
mod packets;
mod place;
mod run;
mod sizes;
mod split;
mod stream;
#[cfg(unix)]
mod tools;
mod url;
mod usages;
mod vocabulary;

use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    Access, ColumnInfo, ConnectError, ConnectionParams, Credentials, Dialect, Driver,
    DriverConnection, QueryError, Session,
    admin::Administration,
    catalog::{Catalog, Introspect, ObjectName, ObjectRef, RelationSize, Usage},
    data::TableDetails,
    transport::{Target, Transport},
};

pub use dialect::MySqlDialect;

pub struct MySql;

#[async_trait]
impl Driver for MySql {
    fn id(&self) -> &'static str {
        "mysql"
    }

    fn name(&self) -> &'static str {
        "MySQL"
    }

    fn url_schemes(&self) -> &'static [&'static str] {
        &["mysql", "mariadb"]
    }

    fn default_port(&self) -> Option<u16> {
        Some(url::PORT)
    }

    fn shows_all_databases(&self) -> bool {
        true
    }

    fn dialect(&self) -> &'static dyn Dialect {
        &MySqlDialect
    }

    fn default_schema(&self, params: &ConnectionParams) -> Option<String> {
        (!params.database.is_empty()).then(|| params.database.clone())
    }

    fn administration(&self) -> Option<&'static dyn Administration> {
        Some(&admin::MySqlAdministration)
    }

    fn recognizes(&self, url: &str) -> bool {
        url::recognizes(url)
    }

    fn trust_option(&self) -> Option<&'static str> {
        Some(url::FETCH_KEY)
    }

    fn parse_url(&self, url: &str) -> Result<(ConnectionParams, Credentials), ConnectError> {
        url::parse(url)
    }

    fn targets(&self, params: &ConnectionParams) -> Vec<Target> {
        connect::targets(params)
    }

    async fn connect(
        &self,
        params: &ConnectionParams,
        access: &Access,
        transport: Arc<dyn Transport>,
    ) -> Result<Box<dyn DriverConnection>, ConnectError> {
        Ok(Box::new(connect::connect(params, access, transport).await?))
    }

    async fn introspect(
        &self,
        session: &Session,
        what: &Introspect,
    ) -> Result<Catalog, QueryError> {
        introspect::introspect(session, what).await
    }

    /// The connection checks that itself before it stops a statement, as only
    /// it knows the database that names belong to.
    async fn only_reads(&self, _: &Session, _: &str) -> bool {
        true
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
        columns::resolve(session, columns).await
    }

    #[cfg(unix)]
    fn client(&self) -> Option<&'static dyn crate::client::ClientProgram> {
        Some(&client::MySqlClient)
    }

    #[cfg(unix)]
    fn backup_tools(&self) -> Option<&'static dyn crate::transfer::BackupTools> {
        Some(&tools::MySqlTools)
    }
}
