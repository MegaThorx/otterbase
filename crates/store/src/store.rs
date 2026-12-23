use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use async_channel::{Receiver, Sender, bounded, unbounded};
use rusqlite::Connection;

use crate::{StoreError, migrate};

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// The local database. Clones share it.
///
/// Work is done in the order it was asked for. Dropping a [`Reply`] doesn't
/// cancel anything, so a write can be sent off and forgotten.
#[derive(Clone)]
pub struct Store {
    jobs: Sender<Job>,
}

impl Store {
    /// Opens the database in `folder`, creating both if needed.
    ///
    /// The store works right away. If the file can't be used, the reply says
    /// why, and everything is kept in memory instead.
    pub fn open(folder: Option<PathBuf>) -> (Self, Reply<()>) {
        let (jobs, queue) = unbounded::<Job>();
        let (opened, reply) = bounded(1);
        let thread = std::thread::Builder::new().name("otterbase-store".into());
        let spawned = thread.spawn(move || {
            let result = folder
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "there is no home folder"))
                .map_err(StoreError::from)
                .and_then(|folder| open_file(&folder));
            let (connection, result) = match result {
                Ok(connection) => (Ok(connection), Ok(())),
                Err(error) => (open_memory(), Err(error)),
            };
            let _ = opened.try_send(result);
            // Without even that, every job is dropped and its reply reports it.
            let Ok(mut connection) = connection else {
                return;
            };
            while let Ok(job) = queue.recv_blocking() {
                job(&mut connection);
            }
        });
        // If the thread didn't start, the queue is gone and replies say so.
        drop(spawned);
        (Self { jobs }, Reply(reply))
    }

    /// A store that forgets everything, for tests.
    pub fn in_memory() -> Self {
        let (jobs, queue) = unbounded::<Job>();
        std::thread::spawn(move || {
            if let Ok(mut connection) = open_memory() {
                while let Ok(job) = queue.recv_blocking() {
                    job(&mut connection);
                }
            }
        });
        Self { jobs }
    }

    /// Runs `work` on the store's thread. The repositories are built on this.
    pub fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Reply<T> {
        let (tx, rx) = bounded(1);
        let job: Job = Box::new(move |connection| {
            let _ = tx.try_send(work(connection));
        });
        // If the thread is gone, so is `tx`, and the reply says so.
        let _ = self.jobs.try_send(job);
        Reply(rx)
    }

    /// Replies once everything asked for so far is written.
    pub fn flush(&self) -> Reply<()> {
        self.run(|_| Ok(()))
    }
}

/// An answer that is still on its way.
#[must_use = "drop it on purpose if the answer doesn't matter"]
pub struct Reply<T>(Receiver<Result<T, StoreError>>);

impl<T> Reply<T> {
    pub async fn recv(self) -> Result<T, StoreError> {
        self.0.recv().await.unwrap_or(Err(StoreError::Closed))
    }

    /// Never call this on the interface thread, except when quitting.
    pub fn recv_blocking(self) -> Result<T, StoreError> {
        self.0.recv_blocking().unwrap_or(Err(StoreError::Closed))
    }
}

fn open_file(folder: &Path) -> Result<Connection, StoreError> {
    create_private(folder)?;
    let connection = Connection::open(folder.join("otterbase.db"))?;
    // Another window may be writing at the same moment.
    connection.busy_timeout(Duration::from_secs(5))?;
    // Survives a crash of the app at any point, without waiting for the disk
    // on every write.
    connection.pragma_update(None, "journal_mode", "wal")?;
    connection.pragma_update(None, "synchronous", "normal")?;
    prepare(connection)
}

fn open_memory() -> Result<Connection, StoreError> {
    prepare(Connection::open_in_memory()?)
}

fn prepare(mut connection: Connection) -> Result<Connection, StoreError> {
    connection.pragma_update(None, "foreign_keys", true)?;
    migrate::run(&mut connection, migrate::ALL)?;
    Ok(connection)
}

/// Queries can hold private data, so only the user may look inside.
fn create_private(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}
