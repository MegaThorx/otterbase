use std::sync::Arc;

use async_channel::{Receiver, bounded};
use tokio::sync::{Semaphore, watch};

use super::Output;
use crate::QueryEvent;

/// Batches that may wait for the interface before the server is slowed down.
const EVENT_BUFFER: usize = 8;

/// A running query. Dropping it cancels the query.
pub struct Query {
    events: Receiver<QueryEvent>,
    demand: Arc<Semaphore>,
    cancel: watch::Sender<bool>,
}

pub(super) fn channel(page: usize) -> (Query, Output) {
    let (tx, events) = bounded(EVENT_BUFFER);
    let demand = Arc::new(Semaphore::new(1));
    let (cancel, cancelled) = watch::channel(false);
    let output = Output::new(page, demand.clone(), cancelled, tx);
    let query = Query {
        events,
        demand,
        cancel,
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
        self.cancel.send_replace(true);
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        self.cancel();
    }
}
