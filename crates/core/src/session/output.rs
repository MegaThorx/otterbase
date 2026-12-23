use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use async_channel::Sender;
use futures_util::{FutureExt as _, Stream, StreamExt as _};
use tokio::sync::{Semaphore, watch};

use crate::{ColumnInfo, Notice, QueryEvent, RowBatch};

/// How long rows may wait for a batch to fill before they are sent anyway.
const FLUSH_AFTER: Duration = Duration::from_millis(8);

/// Where a driver delivers results. It packs rows into batches, makes the
/// driver wait between pages, and passes on cancelling, so that all databases
/// behave alike.
pub struct Output {
    page: usize,
    page_left: usize,
    paused: Duration,
    demand: Arc<Semaphore>,
    cancelled: watch::Receiver<bool>,
    cancel_reported: bool,
    batch: RowBatch,
    batch_started: Instant,
    tx: Sender<QueryEvent>,
}

/// What a driver should do next. See [`Output::next`].
pub enum Step<T> {
    Message(T),
    /// Tell the server to stop, then go on reading until it has.
    Cancel,
}

impl Output {
    pub(super) fn new(
        page: usize,
        demand: Arc<Semaphore>,
        cancelled: watch::Receiver<bool>,
        tx: Sender<QueryEvent>,
    ) -> Self {
        Self {
            page: page.max(1),
            page_left: 0,
            paused: Duration::ZERO,
            demand,
            cancelled,
            cancel_reported: false,
            batch: RowBatch::new(0),
            batch_started: Instant::now(),
            tx,
        }
    }

    /// Waits for the next message from the server, or for the user to cancel,
    /// which is reported once. Rows already received are passed on meanwhile.
    pub async fn next<S: Stream + Unpin>(&mut self, messages: &mut S) -> Step<Option<S::Item>> {
        loop {
            if !self.cancel_reported && self.is_cancelled() {
                self.cancel_reported = true;
                return Step::Cancel;
            }
            // What already arrived is taken without setting up a timer.
            if let Some(message) = messages.next().now_or_never() {
                return Step::Message(message);
            }
            let flush_at = self.batch_started + FLUSH_AFTER;
            let rows_wait = tokio::select! {
                message = messages.next() => return Step::Message(message),
                _ = self.cancelled.wait_for(|c| *c), if !self.cancel_reported => false,
                // While rows are waiting, a slow server must not hold them back.
                _ = tokio::time::sleep_until(flush_at.into()), if self.batch.rows() > 0 => true,
            };
            if rows_wait {
                self.flush().await;
            }
        }
    }

    pub async fn start_result(&mut self, columns: Vec<ColumnInfo>) {
        self.flush().await;
        self.batch = RowBatch::new(columns.len());
        self.emit(QueryEvent::Columns(columns)).await;
    }

    /// Adds a row. `cells` is called again if the row didn't fit the batch.
    /// Returns only when the next row is wanted.
    pub async fn row<'a, I>(&mut self, cells: impl Fn() -> I)
    where
        I: Iterator<Item = Option<&'a str>>,
    {
        if self.is_cancelled() {
            // Rows already on their way are dropped, not delivered.
            return;
        }
        if self.page_left == 0 && !self.wait_for_demand().await {
            return;
        }
        self.page_left -= 1;
        if self.batch.rows() == 0 {
            self.batch_started = Instant::now();
        }
        if !self.batch.push_row(cells()) {
            self.flush().await;
            // Servers limit a row to far less than an empty batch can hold.
            let fits = self.batch.push_row(cells());
            debug_assert!(fits);
        }
        if self.batch.is_full() || self.batch_started.elapsed() >= FLUSH_AFTER {
            self.flush().await;
        }
    }

    pub async fn notice(&mut self, notice: Notice) {
        self.flush().await;
        self.emit(QueryEvent::Notice(notice)).await;
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancelled.borrow()
    }

    /// Returns `false` if the query was cancelled instead.
    async fn wait_for_demand(&mut self) -> bool {
        if self.demand.available_permits() == 0 {
            self.flush().await;
            self.emit(QueryEvent::Paused).await;
        }
        let waiting = Instant::now();
        tokio::select! {
            permit = self.demand.acquire() => {
                // The semaphore is never closed.
                if let Ok(permit) = permit {
                    permit.forget();
                }
            }
            _ = self.cancelled.wait_for(|c| *c) => return false,
        }
        self.paused += waiting.elapsed();
        self.page_left = self.page;
        true
    }

    /// How long the server had to wait for us so far.
    pub(super) fn paused(&self) -> Duration {
        self.paused
    }

    /// If nobody listens any more, the query is cancelled and its remaining
    /// messages are read and thrown away.
    pub(super) async fn emit(&mut self, event: QueryEvent) {
        let _ = self.tx.send(event).await;
    }

    pub(super) async fn flush(&mut self) {
        if self.batch.rows() > 0 {
            let empty = RowBatch::new(self.batch.columns());
            let batch = std::mem::replace(&mut self.batch, empty).finish();
            self.emit(QueryEvent::Rows(batch)).await;
        }
    }
}
