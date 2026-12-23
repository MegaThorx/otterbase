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

use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    Access, ColumnInfo, ConnectError, ConnectionParams, Credentials, Dialect, Driver,
    DriverConnection, QueryError, Session,
    catalog::{Catalog, Introspect, ObjectName},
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

    fn default_port(&self) -> u16 {
        url::PORT
    }

    fn dialect(&self) -> &'static dyn Dialect {
        &MySqlDialect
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

    async fn describe_table(
        &self,
        _: &Session,
        _: &ObjectName,
    ) -> Result<Option<TableDetails>, QueryError> {
        Err(QueryError::new(
            "Changing rows isn't supported for MySQL yet.",
        ))
    }

    async fn resolve_columns(
        &self,
        session: &Session,
        columns: &mut [ColumnInfo],
    ) -> Result<(), QueryError> {
        columns::resolve(session, columns).await
    }
}
