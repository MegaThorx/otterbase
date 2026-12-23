use std::{
    borrow::Cow,
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use async_channel::{Receiver, Sender, unbounded};
use uuid::Uuid;

/// Entries kept for whoever subscribes late.
const RECENT: usize = 1000;
/// Longer statements, such as large inserts, are cut in the log.
const MAX_SQL: usize = 64 << 10;

/// Who wanted a statement to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
    /// Written by the user, so it belongs in the history.
    User,
    /// Sent by Otterbase itself, for example to list tables.
    App,
}

/// One statement that was sent to a server, or refused in read-only mode.
#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    /// Tells apart the sessions of one connection.
    pub session: u64,
    /// [`ConnectionProfile::id`](crate::ConnectionProfile::id)
    pub profile: Option<Uuid>,
    /// `user@host/database`
    pub connection: String,
    pub origin: Origin,
    /// Without passwords.
    pub sql: String,
    pub started: SystemTime,
    /// Leaves out the time the server waited for us.
    pub elapsed: Duration,
    pub rows: Option<u64>,
    pub error: Option<String>,
}

/// Every statement the app runs, on any connection. Clones share the log.
#[derive(Clone, Default)]
pub struct StatementLog(Arc<Mutex<Shared>>);

#[derive(Default)]
struct Shared {
    recent: VecDeque<Arc<LogEntry>>,
    subscribers: Vec<Sender<Arc<LogEntry>>>,
}

impl StatementLog {
    /// The latest entries, oldest first.
    pub fn recent(&self) -> Vec<Arc<LogEntry>> {
        self.shared().recent.iter().cloned().collect()
    }

    /// Every entry from now on.
    pub fn subscribe(&self) -> Receiver<Arc<LogEntry>> {
        let (tx, rx) = unbounded();
        self.shared().subscribers.push(tx);
        rx
    }

    pub(super) fn push(&self, entry: LogEntry) {
        let entry = Arc::new(entry);
        let mut shared = self.shared();
        shared
            .subscribers
            .retain(|subscriber| subscriber.try_send(entry.clone()).is_ok());
        if shared.recent.len() == RECENT {
            shared.recent.pop_front();
        }
        shared.recent.push_back(entry);
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for StatementLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StatementLog").finish_non_exhaustive()
    }
}

pub(super) fn shorten(sql: Cow<'_, str>) -> String {
    if sql.len() <= MAX_SQL {
        return sql.into_owned();
    }
    let end = sql.floor_char_boundary(MAX_SQL);
    format!("{} …", &sql[..end])
}
