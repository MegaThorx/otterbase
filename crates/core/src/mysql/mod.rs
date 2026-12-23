//! The driver for MySQL and MariaDB.
//!
//! It speaks the text protocol itself. The ready-made clients either keep
//! their streams to themselves, so that no tunnel can carry them, or read a
//! result to its end when it is dropped. `mysql_common` provides the parts
//! that are easy to get wrong: the handshake and the login methods.

mod columns;
mod connect;
mod dialect;
mod introspect;
mod keywords;
mod packets;
mod place;
mod run;
mod split;
mod stream;
mod url;
mod vocabulary;

use async_trait::async_trait;

use crate::{
    ColumnInfo, ConnectError, ConnectionParams, Credentials, Dialect, Driver, DriverConnection,
    Password, QueryError, Session,
    catalog::{Catalog, Introspect},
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

    fn default_port(&self) -> u16 {
        url::PORT
    }

    fn dialect(&self) -> &'static dyn Dialect {
        &MySqlDialect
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

    async fn resolve_columns(
        &self,
        session: &Session,
        columns: &mut [ColumnInfo],
    ) -> Result<(), QueryError> {
        columns::resolve(session, columns).await
    }
}
