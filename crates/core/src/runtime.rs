use std::{future::Future, time::Duration};

use async_channel::{Receiver, RecvError, bounded};
use tokio::{runtime::Runtime, task::AbortHandle};

use crate::{
    ConnectError, Connection, ConnectionProfile, Credentials, Session, StatementLog, connection,
    driver,
};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Owns the threads that do all network work, and the statement log.
pub struct Core {
    runtime: Runtime,
    log: StatementLog,
}

impl Core {
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("otterbase-net")
            .enable_all()
            .build()?;
        Ok(Self {
            runtime,
            log: StatementLog::default(),
        })
    }

    pub fn log(&self) -> &StatementLog {
        &self.log
    }

    /// Runs any work that needs the network threads.
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Pending<T> {
        Pending::spawn(self.runtime.handle(), work)
    }

    /// Opens a saved connection. Returns at once.
    pub fn open(
        &self,
        profile: &ConnectionProfile,
        credentials: Credentials,
    ) -> Pending<Result<Connection, ConnectError>> {
        let handle = self.runtime.handle().clone();
        let (profile, log) = (profile.clone(), self.log.clone());
        self.spawn(Connection::open(profile, credentials, log, handle))
    }

    /// Opens a single session, for programs that need no more than that.
    pub fn connect(&self, url: &str) -> Pending<Result<Session, ConnectError>> {
        let parsed = parse_url(url);
        let (handle, log) = (self.runtime.handle().clone(), self.log.clone());
        self.spawn(async move {
            let (params, credentials) = parsed?;
            let profile = ConnectionProfile::new(params);
            connection::open_session(&profile, &credentials, &log, &handle).await
        })
    }
}

/// Reads a database URL. What it returns first can be saved, the credentials
/// can't.
pub fn parse_url(url: &str) -> Result<(crate::ConnectionParams, Credentials), ConnectError> {
    let driver = driver::by_url(url).ok_or_else(|| {
        ConnectError::invalid(
            "This isn't a database URL. Use a form such as postgres://user@host:5432/database.",
        )
    })?;
    let (params, password) = driver.parse_url(url.trim())?;
    Ok((params, Credentials::password(password)))
}

/// The result of work on the network threads, readable from any async runtime
/// or none. Dropping it stops the work.
pub struct Pending<T> {
    result: Receiver<T>,
    work: AbortHandle,
}

impl<T: Send + 'static> Pending<T> {
    pub(crate) fn spawn(
        handle: &tokio::runtime::Handle,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Self {
        let (tx, result) = bounded(1);
        let work = handle.spawn(async move {
            let _ = tx.send(work.await).await;
        });
        Self {
            result,
            work: work.abort_handle(),
        }
    }
}

impl<T> Pending<T> {
    /// Fails only if the work panicked or the [`Core`] is gone.
    pub async fn recv(&self) -> Result<T, RecvError> {
        self.result.recv().await
    }

    pub fn recv_blocking(&self) -> Result<T, RecvError> {
        self.result.recv_blocking()
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        self.work.abort();
    }
}
