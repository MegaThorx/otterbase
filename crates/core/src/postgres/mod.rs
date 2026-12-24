//! The PostgreSQL driver.

mod admin;
mod columns;
mod compare;
mod connect;
mod ddl;
mod debug;
mod dialect;
#[cfg(unix)]
mod door;
mod effects;
mod grammar;
mod introspect;
mod keywords;
#[cfg(unix)]
mod programs;
#[cfg(unix)]
mod proxy;
#[cfg(unix)]
mod psql;
mod run;
mod sizes;
mod tap;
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
    client::ClientProgram,
    data::TableDetails,
    debug::Debugger,
    transport::{Target, Transport},
};

pub use dialect::PostgresDialect;
#[cfg(test)]
pub(crate) use dialect::RULES;

pub struct Postgres;

#[async_trait]
impl Driver for Postgres {
    fn id(&self) -> &'static str {
        "postgres"
    }

    fn name(&self) -> &'static str {
        "PostgreSQL"
    }

    fn url_schemes(&self) -> &'static [&'static str] {
        &["postgres", "postgresql"]
    }

    fn recognizes(&self, url: &str) -> bool {
        url::recognizes(url)
    }

    fn default_port(&self) -> Option<u16> {
        Some(5432)
    }

    fn dialect(&self) -> &'static dyn Dialect {
        &PostgresDialect
    }

    fn default_schema(&self, _: &ConnectionParams) -> Option<String> {
        Some("public".into())
    }

    #[cfg(unix)]
    fn client(&self) -> Option<&'static dyn ClientProgram> {
        Some(&psql::Psql)
    }

    fn administration(&self) -> Option<&'static dyn Administration> {
        Some(&admin::PostgresAdministration)
    }

    fn debugger(&self) -> Option<&'static dyn Debugger> {
        Some(&debug::PgDebugger)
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
        let connection = connect::connect(params, access, transport).await?;
        Ok(Box::new(connection))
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

    async fn resolve_columns(
        &self,
        session: &Session,
        columns: &mut [ColumnInfo],
    ) -> Result<(), QueryError> {
        columns::resolve(session, columns).await
    }

    async fn only_reads(&self, session: &Session, statement: &str) -> bool {
        effects::only_reads(session, statement).await
    }

    async fn describe_table(
        &self,
        session: &Session,
        table: &ObjectName,
    ) -> Result<Option<TableDetails>, QueryError> {
        introspect::describe_table(session, table).await
    }

    #[cfg(unix)]
    fn backup_tools(&self) -> Option<&'static dyn crate::transfer::BackupTools> {
        Some(&tools::PgTools)
    }
}
