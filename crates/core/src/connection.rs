use std::sync::Arc;

use tokio::runtime::Handle;

use crate::{
    Capabilities, ColumnInfo, ConnectError, ConnectErrorKind, ConnectionProfile, Credentials,
    Dialect, Driver, QueryError, ServerInfo, Session, StatementLog,
    catalog::{Catalog, Introspect, ObjectName},
    data::TableDetails,
    driver,
    runtime::{CONNECT_TIMEOUT, Pending},
    session::Context,
};

/// A saved connection that is open.
///
/// It keeps one session of its own for reading the catalog, so that browsing
/// never waits behind a running query, and opens as many more as are wanted.
/// Clones share it.
#[derive(Clone)]
pub struct Connection {
    inner: Arc<Inner>,
}

struct Inner {
    profile: ConnectionProfile,
    credentials: Credentials,
    metadata: Session,
    log: StatementLog,
    handle: Handle,
}

impl Connection {
    pub(crate) async fn open(
        profile: ConnectionProfile,
        credentials: Credentials,
        log: StatementLog,
        handle: Handle,
    ) -> Result<Self, ConnectError> {
        let metadata = open_session(&profile, &credentials, &log, &handle).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                profile,
                credentials,
                metadata,
                log,
                handle,
            }),
        })
    }

    pub fn profile(&self) -> &ConnectionProfile {
        &self.inner.profile
    }

    /// `user@host/database`.
    pub fn label(&self) -> &str {
        self.inner.metadata.label()
    }

    pub fn driver(&self) -> &'static dyn Driver {
        self.inner.metadata.driver()
    }

    pub fn dialect(&self) -> &'static dyn Dialect {
        self.driver().dialect()
    }

    pub fn server(&self) -> &ServerInfo {
        self.inner.metadata.server()
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.server().capabilities
    }

    /// The session for the app's own reading. Never run the user's SQL here.
    pub fn metadata(&self) -> &Session {
        &self.inner.metadata
    }

    /// Opens another session, for an editor tab or a long job.
    pub fn open_session(&self) -> Pending<Result<Session, ConnectError>> {
        let inner = self.inner.clone();
        Pending::spawn(&self.inner.handle, async move {
            open_session(
                &inner.profile,
                &inner.credentials,
                &inner.log,
                &inner.handle,
            )
            .await
        })
    }

    /// Reads parts of the catalog. Dropping the result cancels the queries.
    pub fn introspect(&self, what: Introspect) -> Pending<Result<Catalog, QueryError>> {
        let inner = self.inner.clone();
        Pending::spawn(&self.inner.handle, async move {
            let session = &inner.metadata;
            session.driver().introspect(session, &what).await
        })
    }

    /// Looks up the names of types, tables, and columns that a result only
    /// describes by number.
    pub fn resolve_columns(
        &self,
        mut columns: Vec<ColumnInfo>,
    ) -> Pending<Result<Vec<ColumnInfo>, QueryError>> {
        let inner = self.inner.clone();
        Pending::spawn(&self.inner.handle, async move {
            let session = &inner.metadata;
            session
                .driver()
                .resolve_columns(session, &mut columns)
                .await?;
            Ok(columns)
        })
    }

    /// Reads what is needed to show and change the rows of one table, fresh
    /// from the server. `None` if there is no such table.
    pub fn describe_table(
        &self,
        table: &ObjectName,
    ) -> Pending<Result<Option<TableDetails>, QueryError>> {
        let (inner, table) = (self.inner.clone(), table.clone());
        Pending::spawn(&self.inner.handle, async move {
            let session = &inner.metadata;
            session.driver().describe_table(session, &table).await
        })
    }
}

pub(crate) async fn open_session(
    profile: &ConnectionProfile,
    credentials: &Credentials,
    log: &StatementLog,
    handle: &Handle,
) -> Result<Session, ConnectError> {
    let id = &profile.params.driver;
    let driver = driver::by_id(id).ok_or_else(|| {
        ConnectError::unsupported(format!("This version has no driver for “{id}”."))
    })?;
    let label = profile.params.label();
    let connecting = driver.connect(&profile.params, credentials);
    let connection = tokio::time::timeout(CONNECT_TIMEOUT, connecting)
        .await
        .map_err(|_| {
            ConnectError::new(
                ConnectErrorKind::Unreachable,
                format!("{label} didn't answer within 10 seconds."),
            )
        })??;
    let context = Context {
        profile: Some(profile.id),
        label,
        read_only: profile.params.read_only,
        log: log.clone(),
        handle: handle.clone(),
    };
    Ok(Session::new(driver, connection, context))
}
