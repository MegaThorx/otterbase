use std::sync::Arc;

use async_channel::{Receiver, bounded};
use tokio::sync::{Semaphore, watch};

use super::{Origin, Output};
use crate::QueryEvent;

/// Batches that may wait for the interface before the server is slowed down.
const EVENT_BUFFER: usize = 8;

/// What the user wants from a query, each a stronger wish than the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Wish {
    Run,
    /// No more rows are needed, but everything has to take effect.
    Finish,
    Cancel,
}

/// A running query. Dropping it cancels the query, unless it was told to
/// [finish](Query::finish).
pub struct Query {
    events: Receiver<QueryEvent>,
    demand: Arc<Semaphore>,
    wish: watch::Sender<Wish>,
}

pub(super) fn channel(page: usize, origin: Origin) -> (Query, Output) {
    let (tx, events) = bounded(EVENT_BUFFER);
    let demand = Arc::new(Semaphore::new(0));
    let (wish, wished) = watch::channel(Wish::Run);
    let output = Output::new(page, origin == Origin::User, demand.clone(), wished, tx);
    let query = Query {
        events,
        demand,
        wish,
    };
    (query, output)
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
        self.wish.send_replace(Wish::Cancel);
    }

    /// Does the same as [`Query::cancel`] for somebody without the query.
    pub(super) fn canceller(&self) -> impl Fn() + Send + 'static {
        let wish = self.wish.clone();
        move || {
            wish.send_replace(Wish::Cancel);
        }
    }

    /// Gives up on rows that haven't arrived, so that a paused query doesn't
    /// block the session any longer. Unlike with [`Query::cancel`], every
    /// statement still takes effect and an open transaction stays usable. The
    /// server is only stopped where that makes no difference. Otherwise the
    /// rest of the rows is read and thrown away, which can take a while.
    pub fn finish(&self) {
        self.wish.send_if_modified(|wish| {
            let is_new = *wish < Wish::Finish;
            *wish = Wish::Finish.max(*wish);
            is_new
        });
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        if *self.wish.borrow() != Wish::Finish {
            self.cancel();
        }
    }
}
