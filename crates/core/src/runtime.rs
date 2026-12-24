use std::{future::Future, sync::Arc, time::Duration};

use async_channel::{Receiver, RecvError, bounded};
use tokio::{runtime::Runtime, sync::watch, task::AbortHandle};

use crate::{
    Access, ConnectError, Connection, ConnectionProfile, Credentials, Prompts, Session,
    StatementLog, connection::Way, driver,
};

/// Owns the threads that do all network work, and the statement log.
pub struct Core {
    runtime: Runtime,
    log: StatementLog,
    /// Turns true when the app quits. Every tunnel watches it.
    stop: watch::Sender<bool>,
    /// Turns true a moment earlier. Every session listens to it while it runs
    /// something, and gives that up then.
    give_up: watch::Sender<bool>,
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
            stop: watch::Sender::new(false),
            give_up: watch::Sender::new(false),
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

    /// Opens a saved connection. Returns at once. What is missing in
    /// `credentials` makes it fail.
    pub fn open(
        &self,
        profile: &ConnectionProfile,
        credentials: Credentials,
    ) -> Pending<Result<Connection, ConnectError>> {
        self.open_with(profile, credentials, None)
    }

    /// Like [`Core::open`], but asks the user through `prompts` for what is
    /// missing or wrong.
    pub fn open_with(
        &self,
        profile: &ConnectionProfile,
        credentials: Credentials,
        prompts: Option<Prompts>,
    ) -> Pending<Result<Connection, ConnectError>> {
        let access = Access::new(profile.id, credentials, prompts);
        self.spawn(Connection::open(
            profile.clone(),
            access,
            self.log.clone(),
            self.runtime.handle().clone(),
            self.stop.clone(),
            self.give_up.clone(),
        ))
    }

    /// Hears when the user or the system asks the program to end, for programs
    /// without a window. A second request ends it at once.
    pub fn interrupted(&self) -> Receiver<()> {
        let (tx, rx) = bounded(1);
        self.runtime.spawn(async move {
            #[cfg(unix)]
            let mut terminated = {
                use tokio::signal::unix::{SignalKind, signal};
                match signal(SignalKind::terminate()) {
                    Ok(terminated) => terminated,
                    Err(_) => return,
                }
            };
            loop {
                #[cfg(unix)]
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminated.recv() => {}
                }
                #[cfg(not(unix))]
                let _ = tokio::signal::ctrl_c().await;
                if tx.try_send(()).is_err() {
                    std::process::exit(130);
                }
            }
        });
        rx
    }

    /// Stops every query, and then every SSH process, and waits for each of
    /// that for a moment. Call it when the app quits.
    pub fn shut_down(&self) {
        self.give_up.send_replace(true);
        self.runtime.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.give_up.closed()).await;
            self.stop.send_replace(true);
            let _ = tokio::time::timeout(Duration::from_secs(1), self.stop.closed()).await;
        });
    }

    /// Opens a single session, for programs that need no more than that.
    pub fn connect(&self, url: &str) -> Pending<Result<Session, ConnectError>> {
        let parsed = parse_url(url);
        let (handle, log) = (self.runtime.handle().clone(), self.log.clone());
        let (stop, give_up) = (self.stop.clone(), self.give_up.clone());
        self.spawn(async move {
            let (params, credentials) = parsed?;
            let profile = ConnectionProfile::new(params);
            let access = Access::new(profile.id, credentials, None);
            let way = Way::new(profile, access, log, handle, stop, give_up)?;
            Arc::new(way).open_session().await
        })
    }
}

/// Reads a database URL, or one of the other forms a driver knows. What it
/// returns first can be saved, the credentials can't.
pub fn parse_url(url: &str) -> Result<(crate::ConnectionParams, Credentials), ConnectError> {
    let driver = driver::by_url(url).ok_or_else(|| {
        ConnectError::invalid(
            "This isn't a database URL. Use a form such as postgres://user@host:5432/database, \
             or the path of a database file.",
        )
    })?;
    driver.parse_url(url.trim())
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
