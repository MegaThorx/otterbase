//! One conversation with a server, and the only way to send it a statement.
//!
//! [`Session`] keeps the driver's connection to itself. Whatever wants to run
//! SQL, from the editor to introspection, goes through [`Session::run`], which
//! splits the text, enforces read-only mode, and writes the statement log.

mod log;
mod output;
mod query;
mod rows;
mod status;

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use tokio::{
    runtime::Handle,
    sync::{Mutex, OwnedMutexGuard},
};
use uuid::Uuid;

use crate::{
    Driver, DriverConnection, QueryError, QueryEvent, ServerInfo, StatementSummary,
    dialect::{Statement, redact},
};

pub use log::{LogEntry, Origin, StatementLog};
pub use output::{Output, Step};
pub use query::Query;
pub use rows::{Row, Rows};
pub use status::{Status, TransactionState};

/// What a session belongs to, for the log.
#[derive(Clone, Debug)]
pub(crate) struct Context {
    pub profile: Option<Uuid>,
    pub label: String,
    pub read_only: bool,
    pub log: StatementLog,
    pub handle: Handle,
}

/// SQL to run, and what for.
#[derive(Debug, Clone)]
pub struct Request {
    pub sql: String,
    pub origin: Origin,
    /// After this many rows the server is made to wait for
    /// [`Query::fetch_more`].
    pub page: usize,
}

/// An open session. Clones share it.
#[derive(Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

struct Inner {
    id: u64,
    driver: &'static dyn Driver,
    connection: Arc<Mutex<Box<dyn DriverConnection>>>,
    status: Arc<Status>,
    server: ServerInfo,
    context: Context,
}

impl Session {
    pub(crate) fn new(
        driver: &'static dyn Driver,
        connection: Box<dyn DriverConnection>,
        context: Context,
    ) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            inner: Arc::new(Inner {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                driver,
                status: connection.status(),
                server: connection.server().clone(),
                connection: Arc::new(Mutex::new(connection)),
                context,
            }),
        }
    }

    /// `user@host/database`.
    pub fn label(&self) -> &str {
        &self.inner.context.label
    }

    pub fn driver(&self) -> &'static dyn Driver {
        self.inner.driver
    }

    pub fn server(&self) -> &ServerInfo {
        &self.inner.server
    }

    /// The saved connection it belongs to, if it was opened from one.
    pub fn profile(&self) -> Option<Uuid> {
        self.inner.context.profile
    }

    pub fn is_read_only(&self) -> bool {
        self.inner.context.read_only
    }

    pub fn is_closed(&self) -> bool {
        self.inner.status.is_closed()
    }

    /// Resolves when the connection is gone, for whatever reason.
    pub async fn closed(&self) {
        self.inner.status.closed().await;
    }

    /// The state after the last finished statement.
    pub fn transaction(&self) -> TransactionState {
        self.inner.status.transaction()
    }

    /// Runs what the user wrote. See [`Session::run`].
    pub fn execute(&self, sql: &str, page: usize) -> Query {
        self.run(Request {
            sql: sql.to_owned(),
            origin: Origin::User,
            page,
        })
    }

    /// Runs one or more statements and returns at once.
    ///
    /// Statements are sent one by one, each on its own as in `psql`, up to the
    /// first that fails. After `page` rows the server is made to wait, so a
    /// huge table is neither transferred nor held in memory unless it is asked
    /// for. Queries on the same session run one after another.
    pub fn run(&self, request: Request) -> Query {
        let (query, output) = query::channel(request.page);
        let inner = self.inner.clone();
        self.inner.context.handle.spawn(async move {
            // Held until the server is done with this query, including any
            // cancel request, so a late cancel can never hit the next query.
            let connection = inner.connection.clone();
            let mut connection = connection.lock().await;
            inner.run(&mut **connection, request, output).await;
        });
        query
    }

    /// Runs statements of the app itself and collects every row.
    pub async fn fetch(&self, sql: &str) -> Result<Rows, QueryError> {
        collect(self.run(app_request(sql))).await
    }

    /// Waits until the session is free, then keeps it for several statements,
    /// between which nothing else runs.
    pub(crate) async fn exclusive(&self) -> Exclusive {
        Exclusive {
            connection: self.inner.connection.clone().lock_owned().await,
            inner: self.inner.clone(),
        }
    }

    /// Runs work on the network threads to its end.
    pub(crate) fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.inner.context.handle.spawn(work);
    }
}

fn app_request(sql: &str) -> Request {
    Request {
        sql: sql.to_owned(),
        origin: Origin::App,
        page: usize::MAX,
    }
}

async fn collect(query: Query) -> Result<Rows, QueryError> {
    let events = query.events();
    let mut rows = Rows::default();
    let mut affected = 0;
    while let Ok(event) = events.recv().await {
        match event {
            QueryEvent::Columns(columns) => rows = Rows::new(columns),
            QueryEvent::Rows(batch) => rows.push(batch),
            QueryEvent::Failed(error) => return Err(error),
            QueryEvent::StatementDone(done) => affected = done.rows,
            QueryEvent::Finished { .. } => {
                rows.set_affected(affected);
                return Ok(rows);
            }
            QueryEvent::Paused | QueryEvent::Notice(_) => {}
        }
    }
    Err(QueryError::new("The connection was closed."))
}

/// A session that nobody else can use for as long as this lives.
pub(crate) struct Exclusive {
    inner: Arc<Inner>,
    connection: OwnedMutexGuard<Box<dyn DriverConnection>>,
}

impl Exclusive {
    pub fn dialect(&self) -> &'static dyn crate::Dialect {
        self.inner.driver.dialect()
    }

    pub fn transaction(&self) -> TransactionState {
        self.inner.status.transaction()
    }

    /// Like [`Session::fetch`].
    pub async fn fetch(&mut self, sql: &str) -> Result<Rows, QueryError> {
        let request = app_request(sql);
        let (query, output) = query::channel(request.page);
        let run = self.inner.run(&mut **self.connection, request, output);
        let (_, rows) = tokio::join!(run, collect(query));
        rows
    }
}

impl Inner {
    async fn run(
        &self,
        connection: &mut dyn DriverConnection,
        request: Request,
        mut output: Output,
    ) {
        let sql = &request.sql;
        let started = Instant::now();
        let statements = self.driver.dialect().split(sql);
        if let Some((statement, error)) = self.refusal(sql, &statements) {
            let text = &sql[statement.range.clone()];
            self.log(
                &request,
                text,
                SystemTime::now(),
                Duration::ZERO,
                Err(&error),
            );
            return output.emit(QueryEvent::Failed(error)).await;
        }
        for (ix, statement) in statements.iter().enumerate() {
            if output.is_cancelled() {
                let message = match ix {
                    0 => "Cancelled before it started.",
                    _ => "Cancelled.",
                };
                let error = QueryError::new(message);
                return output.emit(QueryEvent::Failed(error)).await;
            }
            // What the statements before did can matter as well: a function
            // may have made the session writable.
            if self.context.read_only && self.status.is_writable() {
                let error = QueryError::new(
                    "This connection is read-only, but the session was made writable. \
                     Connect again to go on.",
                );
                return output.emit(QueryEvent::Failed(error)).await;
            }
            let text = &sql[statement.range.clone()];
            let (started_at, started, paused) =
                (SystemTime::now(), Instant::now(), output.paused());
            let result = connection.run(text, &mut output).await;
            output.flush().await;
            let elapsed = started.elapsed().saturating_sub(output.paused() - paused);
            match result {
                Ok(outcome) => {
                    self.log(&request, text, started_at, elapsed, Ok(outcome.rows));
                    let summary = StatementSummary {
                        range: statement.range.clone(),
                        rows: outcome.rows,
                        tag: outcome.tag,
                        elapsed,
                    };
                    output.emit(QueryEvent::StatementDone(summary)).await;
                }
                Err(mut error) => {
                    self.log(&request, text, started_at, elapsed, Err(&error));
                    error.offset = error.offset.map(|offset| statement.range.start + offset);
                    return output.emit(QueryEvent::Failed(error)).await;
                }
            }
        }
        let elapsed = started.elapsed().saturating_sub(output.paused());
        output.emit(QueryEvent::Finished { elapsed }).await;
    }

    /// The first statement a read-only session won't send, and why. Everything
    /// is checked before anything runs.
    fn refusal<'a>(
        &self,
        sql: &str,
        statements: &'a [Statement],
    ) -> Option<(&'a Statement, QueryError)> {
        if !self.context.read_only {
            return None;
        }
        let dialect = self.driver.dialect();
        statements.iter().find_map(|statement| {
            let message = dialect.read_only_violation(&sql[statement.range.clone()])?;
            let mut error = QueryError::new(message);
            error.offset = Some(statement.body.start);
            Some((statement, error))
        })
    }

    fn log(
        &self,
        request: &Request,
        sql: &str,
        started: SystemTime,
        elapsed: Duration,
        result: Result<u64, &QueryError>,
    ) {
        self.context.log.push(LogEntry {
            session: self.id,
            profile: self.context.profile,
            connection: self.context.label.clone(),
            origin: request.origin,
            sql: log::shorten(redact(sql, self.driver.dialect().lex_rules())),
            started,
            elapsed,
            rows: result.ok(),
            error: result.err().map(|error| error.message.clone()),
        });
    }
}
