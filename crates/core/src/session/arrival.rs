//! Notes when rows came from a server, so that `otterbase --bench` can tell
//! how long they take from there to the screen. Nothing else asks for it, and
//! while nobody does, it costs one look at a flag for each batch.

use std::{
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

static NOTES: Notes = Notes::new();

/// Forgets what was seen, and notes the next row that the user asked for, in
/// any session. What the app reads for itself doesn't count.
pub fn watch() {
    NOTES.watch();
}

/// When the first row since the last [`watch`] was read from the server.
pub fn first_row() -> Option<Instant> {
    NOTES.first_row()
}

/// A batch got its first row.
pub(super) fn row_arrived(at: Instant) {
    NOTES.row_arrived(at);
}

struct Notes {
    watching: AtomicBool,
    first_row: Mutex<Option<Instant>>,
}

impl Notes {
    const fn new() -> Self {
        Self {
            watching: AtomicBool::new(false),
            first_row: Mutex::new(None),
        }
    }

    fn watch(&self) {
        *self
            .first_row
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.watching.store(true, Ordering::Release);
    }

    fn first_row(&self) -> Option<Instant> {
        *self
            .first_row
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn row_arrived(&self, at: Instant) {
        // Later rows are of no interest.
        if self.watching.swap(false, Ordering::AcqRel) {
            *self
                .first_row
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_only_the_first_row_after_watching() {
        let notes = Notes::new();
        let early = Instant::now();
        notes.row_arrived(early);
        assert_eq!(notes.first_row(), None);

        notes.watch();
        assert_eq!(notes.first_row(), None);
        notes.row_arrived(early);
        notes.row_arrived(Instant::now());
        assert_eq!(notes.first_row(), Some(early));

        notes.watch();
        assert_eq!(notes.first_row(), None);
    }
}
