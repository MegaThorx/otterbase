//! The PostgreSQL driver.

mod columns;
mod connect;
mod ddl;
mod dialect;
mod introspect;
mod keywords;
mod run;
mod sizes;
mod tap;
mod url;
mod usages;

use async_trait::async_trait;

use crate::{
    ColumnInfo, ConnectError, ConnectionParams, Credentials, Dialect, Driver, DriverConnection,
    Password, QueryError, Session,
    catalog::{Catalog, Introspect, ObjectRef, RelationSize, Usage},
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

    fn default_port(&self) -> u16 {
        5432
    }

    fn dialect(&self) -> &'static dyn Dialect {
        &PostgresDialect
    }

    fn parse_url(&self, url: &str) -> Result<(ConnectionParams, Option<Password>), ConnectError> {
        url::parse(url)
    }

    async fn connect(
        &self,
        params: &ConnectionParams,
        credentials: &Credentials,
    ) -> Result<Box<dyn DriverConnection>, ConnectError> {
        Ok(Box::new(connect::connect(params, credentials).await?))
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
}
