use std::{
    fmt,
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};

use async_channel::{Receiver, Sender, bounded};
use futures_util::{FutureExt as _, StreamExt as _};
use tokio::sync::{Mutex, Semaphore, watch};
use tokio_postgres::{
    Client, Config, NoTls, SimpleQueryMessage, SimpleQueryRow,
    config::{Host, TargetSessionAttrs},
};

use crate::{
    RowBatch,
    endpoint::{Endpoint, WaitForHangup, dial},
};

/// How long rows may wait for a batch to fill before they are sent anyway.
const FLUSH_AFTER: Duration = Duration::from_millis(8);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Batches that may wait for the interface before the server is slowed down.
const EVENT_BUFFER: usize = 8;

/// Owns the threads that do all network work.
pub struct Core {
    runtime: tokio::runtime::Runtime,
}

impl Core {
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("otterbase-net")
            .enable_all()
            .build()?;
        Ok(Self { runtime })
    }

    /// Starts connecting and returns at once. The result arrives on the channel.
    pub fn connect(&self, url: &str) -> Receiver<Result<Session, ConnectError>> {
        let (tx, rx) = bounded(1);
        let url = url.to_owned();
        let handle = self.runtime.handle().clone();
        self.runtime.spawn(async move {
            let _ = tx.send(connect(&url, handle).await).await;
        });
        rx
    }
}

#[derive(Debug, Clone)]
pub struct ConnectError(String);

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConnectError {}

async fn connect(url: &str, handle: tokio::runtime::Handle) -> Result<Session, ConnectError> {
    // The parser's message is not shown: it may quote part of the URL, which
    // can hold a password.
    let mut config = Config::from_str(url.trim()).map_err(|_| {
        ConnectError(
            "This isn't a valid Postgres URL. Use postgres://user@host:5432/database.".into(),
        )
    })?;
    if config.get_application_name().is_none() {
        config.application_name("Otterbase");
    }
    let label = label(&config);

    if config.get_target_session_attrs() != TargetSessionAttrs::Any {
        return Err(ConnectError(
            "target_session_attrs isn't supported yet. Remove it from the URL.".into(),
        ));
    }

    let open = async {
        let (endpoint, stream) = dial(&config)
            .await
            .map_err(|error| ConnectError(format!("Couldn't reach {label}: {error}")))?;
        let (client, connection) = config
            .connect_raw(stream, NoTls)
            .await
            .map_err(|error| ConnectError(describe(&error)))?;
        Ok((endpoint, client, connection))
    };
    let (endpoint, client, connection) = tokio::time::timeout(CONNECT_TIMEOUT, open)
        .await
        .map_err(|_| ConnectError(format!("{label} didn't answer within 10 seconds.")))??;

    let (closed_tx, closed) = watch::channel(false);
    handle.spawn(async move {
        let _ = connection.await;
        let _ = closed_tx.send(true);
    });
    Ok(Session {
        client: Arc::new(Mutex::new(client)),
        handle,
        endpoint,
        label,
        closed,
    })
}

/// `user@host/database`, never the password.
fn label(config: &Config) -> String {
    let host = match config.get_hosts().first() {
        Some(Host::Tcp(host)) => host.clone(),
        #[cfg(unix)]
        Some(Host::Unix(path)) => path.display().to_string(),
        None => "localhost".into(),
    };
    let user = config.get_user().unwrap_or_default();
    let database = config.get_dbname().unwrap_or(user);
    format!("{user}@{host}/{database}")
}

fn describe(error: &tokio_postgres::Error) -> String {
    if let Some(db) = error.as_db_error() {
        let mut text = format!("{}: {} ({})", db.severity(), db.message(), db.code().code());
        if let Some(detail) = db.detail() {
            text.push_str(&format!("\n{detail}"));
        }
        if let Some(hint) = db.hint() {
            text.push_str(&format!("\nHint: {hint}"));
        }
        return text;
    }
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str(&format!(": {cause_text}"));
        }
        source = cause.source();
    }
    text
}

/// One open database connection.
pub struct Session {
    client: Arc<Mutex<Client>>,
    handle: tokio::runtime::Handle,
    endpoint: Endpoint,
    label: String,
    closed: watch::Receiver<bool>,
}

#[derive(Debug)]
pub enum QueryEvent {
    /// A new result set starts.
    Columns(Vec<String>),
    /// More rows of the current result set.
    Rows(RowBatch),
    /// The requested number of rows has arrived and the server has more.
    /// Nothing else follows until [`Query::fetch_more`] or [`Query::cancel`].
    Paused,
    /// One statement finished, with the number of rows it returned or changed.
    StatementDone(u64),
    /// The query failed or was cancelled. Always the last event.
    Failed(String),
    /// Every statement finished. Always the last event. The time leaves out
    /// pauses, when the server was waiting for us.
    Finished { elapsed: Duration },
}

impl Session {
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Runs one or more statements and returns at once.
    ///
    /// After `page` rows the server is made to wait, so a huge table is neither
    /// transferred nor held in memory unless it is asked for. Queries on the
    /// same session run one after another.
    pub fn execute(&self, sql: &str, page: usize) -> Query {
        let (tx, events) = bounded(EVENT_BUFFER);
        let demand = Arc::new(Semaphore::new(1));
        let (cancel, cancelled) = watch::channel(false);
        let query = Query {
            events,
            demand: demand.clone(),
            cancel,
        };
        let client = self.client.clone();
        let endpoint = self.endpoint.clone();
        let sql = sql.to_owned();
        self.handle.spawn(async move {
            // Held until the server is done with this query, including any
            // cancel request, so a late cancel can never hit the next query.
            let client = client.lock().await;
            Run {
                page: page.max(1),
                page_left: 0,
                paused: Duration::ZERO,
                demand,
                cancelled,
                cancel_sent: false,
                endpoint,
                batch: RowBatch::new(0),
                batch_started: Instant::now(),
                tx,
            }
            .run(&client, &sql)
            .await;
        });
        query
    }
}

/// A running query. Dropping it cancels the query.
pub struct Query {
    events: Receiver<QueryEvent>,
    demand: Arc<Semaphore>,
    cancel: watch::Sender<bool>,
}

impl Query {
    pub fn events(&self) -> Receiver<QueryEvent> {
        self.events.clone()
    }

    /// Asks for one more page after [`QueryEvent::Paused`].
    pub fn fetch_more(&self) {
        self.demand.add_permits(1);
    }

    /// Asks the server to stop. The query then ends with [`QueryEvent::Failed`],
    /// or with [`QueryEvent::Finished`] if the server was already done.
    pub fn cancel(&self) {
        self.cancel.send_replace(true);
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        self.cancel();
    }
}

enum Step<T> {
    Message(T),
    Cancel,
    Flush,
}

struct Run {
    page: usize,
    page_left: usize,
    paused: Duration,
    demand: Arc<Semaphore>,
    cancelled: watch::Receiver<bool>,
    cancel_sent: bool,
    endpoint: Endpoint,
    batch: RowBatch,
    batch_started: Instant,
    tx: Sender<QueryEvent>,
}

impl Run {
    async fn run(mut self, client: &Client, sql: &str) {
        let started = Instant::now();
        if *self.cancelled.borrow() {
            self.emit(QueryEvent::Failed("Cancelled before it started.".into()))
                .await;
            return;
        }
        let stream = match client.simple_query_raw(sql).await {
            Ok(stream) => stream,
            Err(error) => {
                self.emit(QueryEvent::Failed(describe(&error))).await;
                return;
            }
        };
        let mut stream = std::pin::pin!(stream);

        loop {
            if !self.cancel_sent && *self.cancelled.borrow() {
                self.send_cancel(client).await;
            }
            // Rows that already arrived are taken without setting up a timer.
            let ready = stream.next().now_or_never();
            let next = match ready {
                Some(next) => next,
                None => {
                    let flush_at = self.batch_started + FLUSH_AFTER;
                    let step = tokio::select! {
                        next = stream.next() => Step::Message(next),
                        _ = self.cancelled.wait_for(|c| *c), if !self.cancel_sent => Step::Cancel,
                        // While rows are waiting, a slow server must not hold them back.
                        _ = tokio::time::sleep_until(flush_at.into()), if self.batch.rows() > 0 => {
                            Step::Flush
                        }
                    };
                    match step {
                        Step::Message(next) => next,
                        Step::Cancel => continue,
                        Step::Flush => {
                            self.flush().await;
                            continue;
                        }
                    }
                }
            };
            match next {
                Some(Ok(SimpleQueryMessage::RowDescription(columns))) => {
                    let names: Vec<_> = columns.iter().map(|c| c.name().to_owned()).collect();
                    self.batch = RowBatch::new(names.len());
                    self.emit(QueryEvent::Columns(names)).await;
                }
                Some(Ok(SimpleQueryMessage::Row(row))) => self.row(row).await,
                Some(Ok(SimpleQueryMessage::CommandComplete(rows))) => {
                    self.flush().await;
                    self.emit(QueryEvent::StatementDone(rows)).await;
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    self.flush().await;
                    self.emit(QueryEvent::Failed(describe(&error))).await;
                    return;
                }
                None => {
                    self.flush().await;
                    let elapsed = started.elapsed().saturating_sub(self.paused);
                    self.emit(QueryEvent::Finished { elapsed }).await;
                    return;
                }
            }
        }
    }

    async fn row(&mut self, row: SimpleQueryRow) {
        if *self.cancelled.borrow() {
            // Rows already on their way are dropped, not delivered.
            return;
        }
        if self.page_left == 0 {
            if self.demand.available_permits() == 0 {
                self.flush().await;
                self.emit(QueryEvent::Paused).await;
            }
            let waiting = Instant::now();
            tokio::select! {
                permit = self.demand.acquire() => {
                    permit.expect("the semaphore is never closed").forget();
                }
                _ = self.cancelled.wait_for(|c| *c) => return,
            }
            self.paused += waiting.elapsed();
            self.page_left = self.page;
        }
        self.page_left -= 1;
        if self.batch.rows() == 0 {
            self.batch_started = Instant::now();
        }
        let cells = || (0..row.len()).map(|ix| row.get(ix));
        if !self.batch.push_row(cells()) {
            self.flush().await;
            // Postgres limits a row to far less than an empty batch can hold.
            let fits = self.batch.push_row(cells());
            debug_assert!(fits);
        }
        if self.batch.is_full() || self.batch_started.elapsed() >= FLUSH_AFTER {
            self.flush().await;
        }
    }

    async fn send_cancel(&mut self, client: &Client) {
        self.cancel_sent = true;
        let token = client.cancel_token();
        let request = async {
            let stream = WaitForHangup(self.endpoint.open().await.ok()?);
            token.cancel_query_raw(stream, NoTls).await.ok()
        };
        // If this fails the connection is gone too, and the stream reports it.
        let _ = tokio::time::timeout(CONNECT_TIMEOUT, request).await;
    }

    /// If nobody listens any more, the query is cancelled and its remaining
    /// messages are read and thrown away.
    async fn emit(&mut self, event: QueryEvent) {
        let _ = self.tx.send(event).await;
    }

    async fn flush(&mut self) {
        if self.batch.rows() > 0 {
            let empty = RowBatch::new(self.batch.columns());
            let batch = std::mem::replace(&mut self.batch, empty).finish();
            self.emit(QueryEvent::Rows(batch)).await;
        }
    }
}
