//! One conversation with a server, and the only way to send it a statement.
//!
//! [`Session`] keeps the driver's connection to itself. Whatever wants to run
//! SQL, from the editor to introspection, goes through [`Session::run`], which
//! splits the text, enforces read-only mode, and writes the statement log.

pub mod arrival;
mod copy;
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

use futures_util::{FutureExt as _, future::BoxFuture};
use tokio::{
    runtime::Handle,
    sync::{Mutex, OwnedMutexGuard, watch},
};
use uuid::Uuid;

use crate::{
    Driver, DriverConnection, Outcome, QueryError, QueryEvent, ServerInfo, StatementSummary,
    connection::Way,
    dialect::{Statement, StatementClass, redact},
    runtime::Pending,
};

pub use copy::{CopyChunk, CopyError, CopyIn, CopyOut, CopySink, CopySource, CopyStep};
pub use log::{LogEntry, Origin, StatementLog};
use output::Ending;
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
    /// Tells when the app quits, which waits for those that listen.
    pub give_up: watch::Sender<()>,
    /// Leads to a session that can look something up in the catalog while this
    /// one is busy. `None` for that session itself.
    pub way: Option<Arc<Way>>,
}

/// SQL to run, and what for.
#[derive(Debug, Clone)]
pub struct Request {
    pub sql: String,
    pub origin: Origin,
    /// After this many rows the server is made to wait for
    /// [`Query::fetch_more`].
    pub page: usize,
    /// For committing by hand: what starts a transaction, which is sent ahead
    /// of each statement that would run outside of one.
    pub begin: Option<String>,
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
    pub(crate) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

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
            begin: None,
        })
    }

    /// Runs one or more statements and returns at once.
    ///
    /// Statements are sent one by one, each on its own as in `psql`, up to the
    /// first that fails. After `page` rows the server is made to wait, so a
    /// huge table is neither transferred nor held in memory unless it is asked
    /// for. Queries on the same session run one after another, so a new one
    /// waits until the last is told to [finish](Query::finish) or cancelled.
    pub fn run(&self, request: Request) -> Query {
        let (query, output) = query::channel(request.page, request.origin);
        let inner = self.inner.clone();
        let mut give_up = self.inner.context.give_up.subscribe();
        let cancel = query.canceller();
        self.inner.context.handle.spawn(async move {
            let mut run = std::pin::pin!(async {
                // Held until the server is done with this query, including any
                // cancel request, so a late cancel can never hit the next query.
                let connection = inner.connection.clone();
                let mut connection = connection.lock().await;
                inner.run(&mut **connection, request, output).await;
            });
            tokio::select! {
                () = &mut run => return,
                _ = give_up.changed() => cancel(),
            }
            run.await;
        });
        query
    }

    /// Runs statements of the app itself and collects every row.
    pub async fn fetch(&self, sql: &str) -> Result<Rows, QueryError> {
        collect(self.run(app_request(sql))).await
    }

    /// Lets the server read one statement without running it, to find mistakes.
    /// `None` if the driver can't do that. Only for a session of its own: in an
    /// open transaction, a mistake would break it.
    ///
    /// Nothing is logged, as nothing runs.
    pub fn examine(&self, statement: &str) -> Pending<Option<Result<(), QueryError>>> {
        let (inner, statement) = (self.inner.clone(), statement.to_owned());
        Pending::spawn(&self.inner.context.handle, async move {
            let mut connection = inner.connection.lock().await;
            connection.examine(&statement).await
        })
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
        begin: None,
    }
}

async fn collect(query: Query) -> Result<Rows, QueryError> {
    let events = query.events();
    let mut rows = Rows::default();
    let (mut affected, mut tag) = (0, None);
    while let Ok(event) = events.recv().await {
        match event {
            QueryEvent::Columns(columns) => rows = Rows::new(columns),
            QueryEvent::Rows(batch) => rows.push(batch),
            QueryEvent::Failed(error) => return Err(error),
            QueryEvent::StatementDone(done) => (affected, tag) = (done.rows, done.tag),
            QueryEvent::Finished { .. } => {
                rows.finish(affected, tag);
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
        let (query, output) = query::channel(request.page, request.origin);
        let run = self.inner.run(&mut **self.connection, request, output);
        // A job on a thread of its own may be the one that waits here.
        let mut both = std::pin::pin!(async { tokio::join!(run, collect(query)) });
        let handle = &self.inner.context.handle;
        let (_, rows) = std::future::poll_fn(|cx| {
            let _runtime = handle.enter();
            both.as_mut().poll(cx)
        })
        .await;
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
            if let Some(error) = self.made_writable() {
                return output.emit(QueryEvent::Failed(error)).await;
            }
            let text = &sql[statement.range.clone()];
            let class = self.driver.dialect().classify(text);
            let in_transaction = self.status.transaction() != TransactionState::None;
            if let Some(begin) = &request.begin
                && !in_transaction
                && class != StatementClass::Transaction
            {
                output.start_statement(Ending::default());
                if let Err(error) = self.begin(connection, begin, &mut output).await {
                    return output.emit(QueryEvent::Failed(error)).await;
                }
            }
            // For most, stopping it would break an open transaction, and take
            // back what its functions have written.
            let keeps_transaction = self.driver.dialect().stopping_keeps_transaction()
                || self.status.transaction() == TransactionState::None;
            let can_stop = class == StatementClass::Query
                && keeps_transaction
                && self.driver.dialect().only_reads(text);
            output.start_statement(Ending {
                more_statements: ix + 1 < statements.len(),
                can_stop: can_stop.then(|| self.only_reads(text)).flatten(),
            });
            let (started_at, started, paused) =
                (SystemTime::now(), Instant::now(), output.paused());
            let result = connection.run(text, &mut output).await;
            output.flush().await;
            let elapsed = started.elapsed().saturating_sub(output.paused() - paused);
            let cut_off = output.cut_off();
            let result = match (result, cut_off) {
                (Err(_), Some(rows)) if output.was_stopped() && !self.status.is_closed() => {
                    Ok(Outcome { rows, tag: None })
                }
                (result, _) => result,
            };
            match result {
                Ok(outcome) => {
                    self.log(&request, text, started_at, elapsed, Ok(outcome.rows));
                    let summary = StatementSummary {
                        range: statement.range.clone(),
                        rows: outcome.rows,
                        cut_off,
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

    /// Asks the server whether a statement that seems to only read really
    /// does.
    fn only_reads(&self, statement: &str) -> Option<BoxFuture<'static, bool>> {
        let (driver, statement) = (self.driver, statement.to_owned());
        let way = self.context.way.clone()?;
        let check = async move {
            match way.metadata().await {
                Ok(session) => driver.only_reads(session, &statement).await,
                Err(_) => false,
            }
        };
        Some(check.boxed())
    }

    async fn begin(
        &self,
        connection: &mut dyn DriverConnection,
        sql: &str,
        output: &mut Output,
    ) -> Result<(), QueryError> {
        let (started_at, started) = (SystemTime::now(), Instant::now());
        let mut result = Ok(Outcome::default());
        for statement in self.driver.dialect().split(sql) {
            result = connection.run(&sql[statement.range], output).await;
            if result.is_err() {
                break;
            }
        }
        let request = Request {
            sql: sql.to_owned(),
            origin: Origin::App,
            page: 0,
            begin: None,
        };
        let logged = result.as_ref().map(|outcome| outcome.rows);
        self.log(&request, sql, started_at, started.elapsed(), logged);
        // The position belongs to a text the user doesn't see.
        result.map(drop).map_err(|error| QueryError {
            offset: None,
            ..error
        })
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

    fn made_writable(&self) -> Option<QueryError> {
        (self.context.read_only && self.status.is_writable()).then(|| {
            QueryError::new(
                "This connection is read-only, but the session was made writable. \
                 Connect again to go on.",
            )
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
