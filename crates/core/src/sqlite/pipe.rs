//! The way of rows from the thread of a session to whoever wants them. Only a
//! few pieces fit, so that the thread waits when nobody takes them.

use std::{
    pin::Pin,
    sync::{Arc, Condvar, Mutex, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use async_channel::{Receiver, Sender, unbounded};
use futures_util::Stream;

use crate::{ColumnInfo, QueryError, RowBatch};

/// Pieces that may be on their way.
const ROOM: usize = 4;

pub(super) enum Piece {
    Columns(Vec<ColumnInfo>),
    /// Takes up room until [`Pieces::taken`] is called.
    Rows(RowBatch),
    Done(Result<Ended, QueryError>),
}

/// How a statement ended.
pub(super) struct Ended {
    /// Rows changed or read.
    pub rows: u64,
    /// It only read rows.
    pub reads: bool,
    /// It stopped because nobody wanted more.
    pub left: bool,
}

#[derive(Default)]
struct Room {
    used: Mutex<Used>,
    changed: Condvar,
}

#[derive(Default)]
struct Used {
    pieces: usize,
    /// Nobody wants more.
    closed: bool,
}

impl Room {
    fn change(&self, act: impl FnOnce(&mut Used)) {
        act(&mut self.used.lock().unwrap_or_else(PoisonError::into_inner));
        self.changed.notify_all();
    }
}

/// The end that the thread has.
pub(super) struct Pipe {
    to: Sender<Piece>,
    room: Arc<Room>,
}

/// The other end.
pub(super) struct Pieces {
    from: Pin<Box<Receiver<Piece>>>,
    room: Arc<Room>,
}

/// Wakes a thread that waits for room.
#[derive(Clone)]
pub(super) struct Closer(Arc<Room>);

impl Closer {
    pub fn close(&self) {
        self.0.change(|used| used.closed = true);
    }
}

pub(super) fn pipe() -> (Pipe, Pieces) {
    let (to, from) = unbounded();
    let room = Arc::<Room>::default();
    let pipe = Pipe {
        to,
        room: room.clone(),
    };
    let from = Box::pin(from);
    (pipe, Pieces { from, room })
}

/// What came of waiting for room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Waited {
    Room,
    TooLong,
    Closed,
}

impl Pipe {
    /// Waits until another piece fits, at most this long.
    pub fn wait(&self, limit: Option<Duration>) -> Waited {
        let used = self
            .room
            .used
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let is_full = |used: &mut Used| used.pieces >= ROOM && !used.closed;
        let used = match limit {
            None => {
                let waited = self.room.changed.wait_while(used, is_full);
                waited.unwrap_or_else(PoisonError::into_inner)
            }
            Some(limit) => {
                let waited = self.room.changed.wait_timeout_while(used, limit, is_full);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
        match (used.closed, used.pieces < ROOM) {
            (true, _) => Waited::Closed,
            (false, true) => Waited::Room,
            (false, false) => Waited::TooLong,
        }
    }

    /// Sends a piece, whether there is room or not.
    pub fn send(&self, piece: Piece) {
        if matches!(piece, Piece::Rows(_)) {
            self.room.change(|used| used.pieces += 1);
        }
        let _ = self.to.try_send(piece);
    }
}

impl Pieces {
    /// Makes room, once the rows of a piece have found their place.
    pub fn taken(&self) {
        self.room
            .change(|used| used.pieces = used.pieces.saturating_sub(1));
    }

    pub fn closer(&self) -> Closer {
        Closer(self.room.clone())
    }
}

impl Stream for Pieces {
    type Item = Piece;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Piece>> {
        self.from.as_mut().poll_next(cx)
    }
}

impl Drop for Pieces {
    fn drop(&mut self) {
        self.closer().close();
    }
}
