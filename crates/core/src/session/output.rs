use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use async_channel::Sender;
use futures_util::{FutureExt as _, Stream, StreamExt as _, future::BoxFuture};
use tokio::sync::{Semaphore, watch};

use super::{arrival, query::Wish};
use crate::{ColumnInfo, Notice, QueryEvent, RowBatch, Storage};

/// How long rows may wait for a batch to fill before they are sent anyway.
const FLUSH_AFTER: Duration = Duration::from_millis(8);

/// How long a statement may go on after the server was told to stop it, before
/// it is told again: servers ignore what comes before the statement has begun.
/// Each time takes twice as long, up to `ASK_LAST`.
const ASK_AGAIN: Duration = Duration::from_millis(500);
const ASK_LAST: Duration = Duration::from_secs(8);

/// Where a driver delivers results. It packs rows into batches, makes the
/// driver wait between pages, and passes on cancelling, so that all databases
/// behave alike.
pub struct Output {
    page: usize,
    page_left: usize,
    paused: Duration,
    demand: Arc<Semaphore>,
    wish: watch::Receiver<Wish>,
    cancel_reported: bool,
    /// When to report it again, and how long to wait after that.
    again: Option<(Instant, Duration)>,
    /// Rows of the current statement are thrown away from now on.
    skipping: bool,
    /// What to do with a statement whose rows aren't needed any more.
    ending: Ending,
    /// Rows of the current statement that were passed on.
    delivered: u64,
    batch: RowBatch,
    batch_started: Instant,
    /// The user asked for the rows, so `arrival` hears of them.
    by_user: bool,
    tx: Sender<QueryEvent>,
}

/// How a statement may end after its first page.
#[derive(Default)]
pub(super) struct Ending {
    /// Another statement waits, so there is no pause for more rows.
    pub more_statements: bool,
    /// Finds out whether stopping the server changes nothing but the time it
    /// takes. It only starts once that matters. `None` if it is known not to.
    pub can_stop: Option<BoxFuture<'static, bool>>,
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
        by_user: bool,
        demand: Arc<Semaphore>,
        wish: watch::Receiver<Wish>,
        tx: Sender<QueryEvent>,
    ) -> Self {
        Self {
            page: page.max(1),
            page_left: 0,
            paused: Duration::ZERO,
            demand,
            wish,
            cancel_reported: false,
            again: None,
            skipping: false,
            ending: Ending::default(),
            delivered: 0,
            batch: RowBatch::new(0),
            batch_started: Instant::now(),
            by_user,
            tx,
        }
    }

    /// Waits for the next message from the server, or for the user to cancel,
    /// which is reported until the messages end. Rows already received are
    /// passed on meanwhile.
    pub async fn next<S: Stream + Unpin>(&mut self, messages: &mut S) -> Step<Option<S::Item>> {
        loop {
            if !self.cancel_reported && self.is_cancelled() {
                return self.report_cancel(ASK_AGAIN);
            }
            if let Some((at, pause)) = self.again
                && at <= Instant::now()
            {
                return self.report_cancel((pause * 2).min(ASK_LAST));
            }
            let check = self.ending.can_stop.as_mut();
            let mut check = check.filter(|_| self.skipping && !self.cancel_reported);
            // Rows go on being read until there is an answer.
            if let Some(can_stop) = check.as_mut().and_then(|check| check.now_or_never()) {
                self.ending.can_stop = None;
                match can_stop {
                    true => return self.report_cancel(ASK_AGAIN),
                    false => continue,
                }
            }
            // What already arrived is taken without setting up a timer.
            if let Some(message) = messages.next().now_or_never() {
                return Step::Message(message);
            }
            let flush_at = self.batch_started + FLUSH_AFTER;
            let again = self.again.map(|(at, _)| at);
            let rows_wait = tokio::select! {
                message = messages.next() => return Step::Message(message),
                can_stop = async { check.unwrap().await }, if check.is_some() => {
                    self.ending.can_stop = Some(std::future::ready(can_stop).boxed());
                    false
                }
                _ = self.wish.wait_for(|wish| *wish == Wish::Cancel), if !self.cancel_reported => false,
                _ = async { tokio::time::sleep_until(again.unwrap().into()).await }, if again.is_some() => false,
                // While rows are waiting, a slow server must not hold them back.
                _ = tokio::time::sleep_until(flush_at.into()), if self.batch.rows() > 0 => true,
            };
            if rows_wait {
                self.flush().await;
            }
        }
    }

    /// The pause starts now, though telling the server takes a moment too.
    fn report_cancel<T>(&mut self, pause: Duration) -> Step<T> {
        self.cancel_reported = true;
        self.again = Some((Instant::now() + pause, pause));
        Step::Cancel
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
        self.add(|batch| batch.push_row(cells())).await;
    }

    /// The same for databases where a value can be of another kind than its
    /// column.
    pub async fn stored_row<'a, I>(&mut self, cells: impl Fn() -> I)
    where
        I: Iterator<Item = Option<(&'a str, Storage)>> + Clone,
    {
        self.add(|batch| batch.push_stored(cells())).await;
    }

    /// Whether more rows would be thrown away, now or by the time they come.
    pub fn is_skipping(&self) -> bool {
        self.skipping || self.is_cancelled()
    }

    async fn add(&mut self, push: impl Fn(&mut RowBatch) -> bool) {
        if self.is_cancelled() || self.skipping {
            // Rows already on their way are dropped, not delivered.
            return;
        }
        if self.page_left == 0 && !self.wait_for_demand().await {
            return;
        }
        self.page_left -= 1;
        self.delivered += 1;
        if self.batch.rows() == 0 {
            self.batch_started = Instant::now();
            if self.by_user {
                arrival::row_arrived(self.batch_started);
            }
        }
        if !push(&mut self.batch) {
            self.flush().await;
            // Servers limit a row to far less than an empty batch can hold.
            let fits = push(&mut self.batch);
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
        *self.wish.borrow() == Wish::Cancel
    }

    /// Gets ready for the next statement of the same query.
    pub(super) fn start_statement(&mut self, ending: Ending) {
        self.ending = ending;
        self.skipping = false;
        self.cancel_reported = false;
        self.again = None;
        self.delivered = 0;
        // Every statement can deliver its first page.
        self.page_left = self.page;
    }

    /// How many rows were passed on if there were more that weren't.
    pub(super) fn cut_off(&self) -> Option<u64> {
        self.skipping.then_some(self.delivered)
    }

    /// Whether an error only says that the server was stopped as intended.
    pub(super) fn was_stopped(&self) -> bool {
        self.skipping && self.cancel_reported && !self.is_cancelled()
    }

    /// Returns `false` if no more rows are wanted.
    async fn wait_for_demand(&mut self) -> bool {
        if self.ending.more_statements || *self.wish.borrow() == Wish::Finish {
            self.skipping = true;
            return false;
        }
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
            wish = self.wish.wait_for(|wish| *wish != Wish::Run) => {
                self.paused += waiting.elapsed();
                self.skipping = wish.is_ok_and(|wish| *wish == Wish::Finish);
                return false;
            }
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
