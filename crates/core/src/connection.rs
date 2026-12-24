use std::{any::Any, borrow::Cow, path::PathBuf, sync::Arc, time::Duration};

use tokio::{
    runtime::Handle,
    sync::{OnceCell, watch},
};

use crate::{
    Access, Capabilities, ColumnInfo, ConnectError, ConnectErrorKind, ConnectionParams,
    ConnectionProfile, Credentials, Dialect, Driver, QueryError, ServerInfo, Session, StatementLog,
    catalog::{Catalog, Introspect, ObjectName, ObjectRef, RelationSize, Usage},
    client::{Client, ClientError},
    data::TableDetails,
    ddl::DdlWriter,
    driver::{self, Outside},
    runtime::Pending,
    session::Context,
    transport::{self, Transport},
};

/// How often to look whether others changed a file.
const LOOK_EVERY: Duration = Duration::from_secs(1);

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
    way: Arc<Way>,
    metadata: Session,
}

/// Everything needed to open another session.
pub(crate) struct Way {
    profile: ConnectionProfile,
    /// What sessions really open with. See [`Driver::hold`].
    params: ConnectionParams,
    _held: Option<Box<dyn Any + Send + Sync>>,
    driver: &'static dyn Driver,
    access: Arc<Access>,
    /// Shared by all sessions, so that there is only one tunnel.
    transport: Arc<dyn Transport>,
    log: StatementLog,
    handle: Handle,
    give_up: watch::Sender<bool>,
    /// The session for the app's own reading.
    metadata: OnceCell<Session>,
}

impl std::fmt::Debug for Way {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Way").finish_non_exhaustive()
    }
}

impl Way {
    pub fn new(
        profile: ConnectionProfile,
        access: Access,
        log: StatementLog,
        handle: Handle,
        stop: watch::Sender<bool>,
        give_up: watch::Sender<bool>,
    ) -> Result<Self, ConnectError> {
        let id = &profile.params.driver;
        let driver = driver::by_id(id).ok_or_else(|| {
            ConnectError::unsupported(format!("This version has no driver for “{id}”."))
        })?;
        let access = Arc::new(access);
        let targets = driver.targets(&profile.params);
        let transport = transport::for_params(&profile.params, targets, access.clone(), stop)?;
        let (params, held) = match driver.hold(&profile.params) {
            Some((params, held)) => (params, Some(held)),
            None => (profile.params.clone(), None),
        };
        Ok(Self {
            profile,
            params,
            _held: held,
            driver,
            access,
            transport,
            log,
            handle,
            give_up,
            metadata: OnceCell::new(),
        })
    }

    /// Opens it if it isn't open yet.
    pub async fn metadata(&self) -> Result<&Session, ConnectError> {
        self.metadata
            .get_or_try_init(|| self.open(None, None))
            .await
    }

    pub async fn open_session(self: &Arc<Self>) -> Result<Session, ConnectError> {
        self.open(Some(self.clone()), None).await
    }

    /// With `options`, the session starts with these settings on top of those
    /// of the connection.
    async fn open(
        &self,
        way: Option<Arc<Self>>,
        options: Option<&str>,
    ) -> Result<Session, ConnectError> {
        match self.try_session(way.clone(), options).await {
            // The tunnel broke since the last session, and nobody noticed yet.
            Err(error)
                if error.kind == ConnectErrorKind::Unreachable
                    && self.transport.is_broken().await =>
            {
                self.try_session(way, options).await
            }
            result => result,
        }
    }

    async fn try_session(
        &self,
        way: Option<Arc<Self>>,
        options: Option<&str>,
    ) -> Result<Session, ConnectError> {
        self.transport.prepare().await?;
        let mut params = Cow::Borrowed(&self.params);
        if let Some(options) = options {
            let all = params.to_mut().options.entry("options".into()).or_default();
            *all = format!("{all} {options}");
        }
        let params = params.as_ref();
        let connection = self
            .driver
            .connect(params, &self.access, self.transport.clone())
            .await?;
        self.access.proved();
        let context = Context {
            profile: Some(self.profile.id),
            label: params.label(),
            read_only: params.read_only,
            log: self.log.clone(),
            handle: self.handle.clone(),
            give_up: self.give_up.clone(),
            way,
        };
        Ok(Session::new(self.driver, connection, context))
    }
}

impl Connection {
    pub(crate) async fn open(
        profile: ConnectionProfile,
        access: Access,
        log: StatementLog,
        handle: Handle,
        stop: watch::Sender<bool>,
        give_up: watch::Sender<bool>,
    ) -> Result<Self, ConnectError> {
        let way = Arc::new(Way::new(profile, access, log, handle, stop, give_up)?);
        let metadata = way.metadata().await?.clone();
        Ok(Self {
            inner: Arc::new(Inner { way, metadata }),
        })
    }

    pub fn profile(&self) -> &ConnectionProfile {
        &self.inner.way.profile
    }

    /// What opened it, including what the user was asked for. Another
    /// connection with the same settings can be opened with these.
    pub fn credentials(&self) -> Credentials {
        self.inner.way.access.credentials().clone()
    }

    /// Gets something each time that [`Self::credentials`] have changed, as a
    /// later session needed others, and have proved to be right.
    pub fn learned(&self) -> async_channel::Receiver<()> {
        self.inner.way.access.learned()
    }

    /// `user@host/database`.
    pub fn label(&self) -> &str {
        self.inner.metadata.label()
    }

    /// What another program needs to take the same way to the server.
    pub(crate) fn way(&self) -> (&Arc<Access>, &Arc<dyn Transport>, &Handle) {
        let way = &self.inner.way;
        (&way.access, &way.transport, &way.handle)
    }

    pub fn driver(&self) -> &'static dyn Driver {
        self.inner.metadata.driver()
    }

    /// See [`Driver::same_file`].
    pub(crate) fn same_file(&self, other: &Self, schema: &str) -> Option<String> {
        let (own, others) = (&self.inner.way.params, &other.inner.way.params);
        let is_same = self.driver().id() == other.driver().id();
        is_same.then(|| self.driver().same_file(own, others, schema))?
    }

    /// Whether this is the same connection.
    pub(crate) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner.way, &other.inner.way)
    }

    pub fn dialect(&self) -> &'static dyn Dialect {
        self.driver().dialect()
    }

    pub fn server(&self) -> &ServerInfo {
        self.inner.metadata.server()
    }

    /// Writes SQL for exactly this server. See [`Dialect::ddl_for`].
    pub fn ddl(&self) -> Option<&'static dyn DdlWriter> {
        self.dialect().ddl_for(self.server())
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
        Pending::spawn(&self.inner.way.handle, async move {
            inner.way.open_session().await
        })
    }

    /// The same for work that is on the network threads already.
    pub(crate) async fn new_session(&self) -> Result<Session, ConnectError> {
        self.inner.way.open_session().await
    }

    /// The same server through the same tunnel, but another database of it.
    pub(crate) async fn to_database(&self, name: &str) -> Result<Self, ConnectError> {
        let known = &self.inner.way;
        let mut profile = known.profile.clone();
        name.clone_into(&mut profile.params.database);
        // Only databases in memory are held, and those have no others.
        let mut params = known.params.clone();
        name.clone_into(&mut params.database);
        let way = Arc::new(Way {
            profile,
            params,
            _held: None,
            driver: known.driver,
            access: known.access.clone(),
            transport: known.transport.clone(),
            log: known.log.clone(),
            handle: known.handle.clone(),
            give_up: known.give_up.clone(),
            metadata: OnceCell::new(),
        });
        let metadata = way.metadata().await?.clone();
        Ok(Self {
            inner: Arc::new(Inner { way, metadata }),
        })
    }

    /// A session that starts with more settings, written as PostgreSQL's
    /// `options`.
    pub(crate) async fn new_session_with(&self, options: &str) -> Result<Session, ConnectError> {
        let way = &self.inner.way;
        way.open(Some(way.clone()), Some(options)).await
    }

    /// Prepares the database's own command line program, such as `psql`, to
    /// connect the way this connection does. Only looks into `folder` for it,
    /// if there is one. `None` if there is no such program. With `read_only`,
    /// its session starts read-only even if this connection isn't.
    pub fn client(
        &self,
        folder: Option<PathBuf>,
        read_only: bool,
    ) -> Option<Pending<Result<Client, ClientError>>> {
        let program = self.driver().client()?;
        let connection = self.clone();
        Some(Pending::spawn(&self.inner.way.handle, async move {
            program
                .prepare(&connection, folder.as_deref(), read_only)
                .await
        }))
    }

    /// Tells what others do to the database, for as long as the receiver is
    /// kept. `None` if nobody can notice.
    pub fn watch(&self) -> Option<async_channel::Receiver<Outside>> {
        let way = &self.inner.way;
        let mut watcher = way.driver.watcher(&way.params)?;
        let (tell, told) = async_channel::bounded(1);
        let session = self.inner.metadata.clone();
        way.handle.spawn(async move {
            while !tell.is_closed() && !session.is_closed() {
                if let Some(outside) = watcher.look(&session).await
                    && tell.send(outside).await.is_err()
                {
                    break;
                }
                tokio::time::sleep(LOOK_EVERY).await;
            }
        });
        Some(told)
    }

    /// Reads parts of the catalog. Dropping the result cancels the queries.
    pub fn introspect(&self, what: Introspect) -> Pending<Result<Catalog, QueryError>> {
        let inner = self.inner.clone();
        Pending::spawn(&self.inner.way.handle, async move {
            let session = &inner.metadata;
            session.driver().introspect(session, &what).await
        })
    }

    /// How much space the tables of a schema take up, or only one of them,
    /// sorted by name. The server has to look at every file for this.
    pub fn sizes(
        &self,
        schema: &str,
        table: Option<&str>,
    ) -> Pending<Result<Vec<RelationSize>, QueryError>> {
        let (inner, schema) = (self.inner.clone(), schema.to_owned());
        let table = table.map(str::to_owned);
        Pending::spawn(&self.inner.way.handle, async move {
            let session = &inner.metadata;
            session
                .driver()
                .sizes(session, &schema, table.as_deref())
                .await
        })
    }

    /// What in the database uses the object. See
    /// [`ObjectKind::has_usages`](crate::catalog::ObjectKind::has_usages).
    pub fn usages(&self, object: &ObjectRef) -> Pending<Result<Vec<Usage>, QueryError>> {
        let (inner, object) = (self.inner.clone(), object.clone());
        Pending::spawn(&self.inner.way.handle, async move {
            let session = &inner.metadata;
            session.driver().usages(session, &object).await
        })
    }

    /// Runs work on the network threads.
    pub(crate) fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Pending<T> {
        Pending::spawn(&self.inner.way.handle, work)
    }

    /// Looks up the names of types, tables, and columns that a result only
    /// describes by number.
    pub fn resolve_columns(
        &self,
        mut columns: Vec<ColumnInfo>,
    ) -> Pending<Result<Vec<ColumnInfo>, QueryError>> {
        let inner = self.inner.clone();
        Pending::spawn(&self.inner.way.handle, async move {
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
        Pending::spawn(&self.inner.way.handle, async move {
            let session = &inner.metadata;
            session.driver().describe_table(session, &table).await
        })
    }
}
