//! Rows in bulk: `COPY`, or whatever a database has like it.
//!
//! The data goes past [`Session::run`], but the statement doesn't: it takes
//! the same checks and is written to the same log.

use std::time::{Instant, SystemTime};

use async_channel::{Receiver, Sender, bounded};
use bytes::Bytes;
use tokio::sync::watch;

use super::{Inner, Session, app_request};
use crate::{DriverConnection, QueryError};

/// Pieces that may wait for the other side before it is slowed down.
const BUFFER: usize = 8;

/// Why rows weren't taken.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyError {
    pub error: QueryError,
    /// Which row was refused, counted from 1, if the server says so.
    pub row: Option<u64>,
    pub column: Option<String>,
}

impl From<QueryError> for CopyError {
    fn from(error: QueryError) -> Self {
        Self {
            error,
            ..Self::default()
        }
    }
}

/// What a driver reads the rows from. See [`DriverConnection::copy_in`].
pub struct CopySource {
    data: Receiver<Option<Bytes>>,
    cancelled: watch::Receiver<bool>,
}

/// What a [`CopySource`] has next.
#[derive(Debug, PartialEq, Eq)]
pub enum CopyStep {
    Data(Bytes),
    /// All rows were there, so they should be kept.
    End,
    /// Nobody wants the rows any more. None of them may be kept.
    Abort,
}

impl CopySource {
    pub async fn next(&mut self) -> CopyStep {
        tokio::select! {
            biased;
            () = cancelled(&mut self.cancelled) => CopyStep::Abort,
            data = self.data.recv() => match data {
                Ok(Some(data)) => CopyStep::Data(data),
                Ok(None) => CopyStep::End,
                Err(_) => CopyStep::Abort,
            },
        }
    }

    /// Resolves once the rows are unwanted, for waiting on the server.
    pub async fn aborted(&mut self) {
        cancelled(&mut self.cancelled).await;
    }
}

/// Where a driver puts the rows it reads. See [`DriverConnection::copy_out`].
pub struct CopySink {
    data: Sender<CopyChunk>,
    cancelled: watch::Receiver<bool>,
}

/// Whole rows as the server wrote them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyChunk {
    pub data: Bytes,
    /// Counts a line with names as well.
    pub rows: u64,
}

impl CopySink {
    /// Returns once the next piece is wanted, or `false` if none ever is.
    pub async fn send(&mut self, chunk: CopyChunk) -> bool {
        tokio::select! {
            biased;
            () = cancelled(&mut self.cancelled) => false,
            sent = self.data.send(chunk) => sent.is_ok(),
        }
    }

    pub async fn aborted(&mut self) {
        cancelled(&mut self.cancelled).await;
    }
}

/// The other end is dropped only together with whoever wants the rows.
async fn cancelled(cancelled: &mut watch::Receiver<bool>) {
    let _ = cancelled.wait_for(|cancelled| *cancelled).await;
}

/// Rows on their way to a server. Dropping it before [`CopyIn::finish`] takes
/// back all of them.
pub struct CopyIn {
    data: Sender<Option<Bytes>>,
    result: Receiver<Result<u64, CopyError>>,
    cancel: watch::Sender<bool>,
}

impl CopyIn {
    /// Hands over more data, in pieces of any size. `false` means that the
    /// server has given up; [`CopyIn::finish`] tells why.
    pub async fn send(&self, data: Bytes) -> bool {
        self.data.send(Some(data)).await.is_ok()
    }

    /// Says that this was all, and returns how many rows were added.
    pub async fn finish(self) -> Result<u64, CopyError> {
        let _ = self.data.send(None).await;
        self.result.recv().await.unwrap_or_else(|_| Err(closed()))
    }
}

impl Drop for CopyIn {
    fn drop(&mut self) {
        self.cancel.send_replace(true);
    }
}

/// Rows on their way from a server. Dropping it stops the server.
pub struct CopyOut {
    data: Receiver<CopyChunk>,
    result: Receiver<Result<u64, CopyError>>,
    cancel: watch::Sender<bool>,
}

impl CopyOut {
    /// The next rows. `None` at the end, or after a failure that
    /// [`CopyOut::finish`] returns.
    pub async fn next(&self) -> Option<CopyChunk> {
        self.data.recv().await.ok()
    }

    /// How many rows there were, without a line with names.
    pub async fn finish(self) -> Result<u64, CopyError> {
        self.result.recv().await.unwrap_or_else(|_| Err(closed()))
    }
}

impl Drop for CopyOut {
    fn drop(&mut self) {
        self.cancel.send_replace(true);
    }
}

fn closed() -> CopyError {
    QueryError::new("The connection was closed.").into()
}

impl Session {
    /// Runs one statement that takes rows from us, in the form it asks for.
    /// See [`Dialect::bulk_load`](crate::Dialect::bulk_load) for writing one.
    pub fn copy_in(&self, sql: &str) -> CopyIn {
        let (data, source) = bounded(BUFFER);
        let (cancel, cancelled) = watch::channel(false);
        let source = CopySource {
            data: source,
            cancelled,
        };
        CopyIn {
            data,
            result: self.copy(sql, Direction::In(source)),
            cancel,
        }
    }

    /// Runs one statement that hands its rows to us in a form of its own.
    pub fn copy_out(&self, sql: &str) -> CopyOut {
        let (sink, data) = bounded(BUFFER);
        let (cancel, cancelled) = watch::channel(false);
        let sink = CopySink {
            data: sink,
            cancelled,
        };
        CopyOut {
            data,
            result: self.copy(sql, Direction::Out(sink)),
            cancel,
        }
    }

    fn copy(&self, sql: &str, direction: Direction) -> Receiver<Result<u64, CopyError>> {
        let (tx, result) = bounded(1);
        let (inner, sql) = (self.inner.clone(), sql.to_owned());
        self.spawn(async move {
            // Held until the server is done, as for any other statement.
            let connection = inner.connection.clone();
            let mut connection = connection.lock().await;
            let done = inner.copy(&mut **connection, sql, direction).await;
            let _ = tx.try_send(done);
        });
        result
    }
}

enum Direction {
    In(CopySource),
    Out(CopySink),
}

impl Direction {
    fn is_cancelled(&self) -> bool {
        let (Self::In(CopySource { cancelled, .. }) | Self::Out(CopySink { cancelled, .. })) = self;
        *cancelled.borrow() || cancelled.has_changed().is_err()
    }
}

impl Inner {
    async fn copy(
        &self,
        connection: &mut dyn DriverConnection,
        sql: String,
        mut direction: Direction,
    ) -> Result<u64, CopyError> {
        if direction.is_cancelled() {
            return Err(QueryError::new("Cancelled before it started.").into());
        }
        let request = app_request(&sql);
        let (started_at, started) = (SystemTime::now(), Instant::now());
        let result = match self.copy_refusal(&sql) {
            Some(error) => Err(error.into()),
            None => match &mut direction {
                Direction::In(source) => connection.copy_in(&sql, source).await,
                Direction::Out(sink) => connection.copy_out(&sql, sink).await,
            },
        };
        let logged = match &result {
            Ok(outcome) => Ok(outcome.rows),
            Err(error) => Err(&error.error),
        };
        self.log(&request, &sql, started_at, started.elapsed(), logged);
        result.map(|outcome| outcome.rows)
    }

    fn copy_refusal(&self, sql: &str) -> Option<QueryError> {
        let statements = self.driver.dialect().split(sql);
        if statements.len() != 1 {
            return Some(QueryError::new(
                "Only one statement can copy rows at a time.",
            ));
        }
        if let Some((_, error)) = self.refusal(sql, &statements) {
            return Some(error);
        }
        self.made_writable()
    }
}
