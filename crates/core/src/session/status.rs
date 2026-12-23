use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use tokio::sync::watch;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum TransactionState {
    #[default]
    None,
    Open,
    /// Only a rollback is possible.
    Failed,
}

/// What a driver keeps the session informed about, even while a query runs.
#[derive(Debug, Default)]
pub struct Status {
    closed: watch::Sender<bool>,
    transaction: AtomicU8,
    writable: AtomicBool,
}

impl Status {
    pub fn set_closed(&self) {
        self.closed.send_replace(true);
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub async fn closed(&self) {
        // An error means the sender is gone, but it is part of `self`.
        let _ = self.closed.subscribe().wait_for(|closed| *closed).await;
    }

    pub fn set_transaction(&self, state: TransactionState) {
        self.transaction.store(state as u8, Ordering::Release);
    }

    pub fn transaction(&self) -> TransactionState {
        match self.transaction.load(Ordering::Acquire) {
            1 => TransactionState::Open,
            2 => TransactionState::Failed,
            _ => TransactionState::None,
        }
    }

    /// The server says new transactions of this session can write. Drivers
    /// that can't tell leave this alone.
    pub fn set_writable(&self, writable: bool) {
        self.writable.store(writable, Ordering::Release);
    }

    pub fn is_writable(&self) -> bool {
        self.writable.load(Ordering::Acquire)
    }
}
