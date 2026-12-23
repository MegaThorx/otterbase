use std::{
    pin::pin,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::Duration,
};

use async_channel::{Receiver, RecvError, Sender, bounded, unbounded};
use futures_util::future::{Either, select};
use tokio::sync::watch;

use super::JobError;

/// How far a job is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// What it is doing, such as the name of the table.
    pub step: String,
    /// Rows done, or whatever else [`Progress::unit`] says.
    pub rows: u64,
    /// The share that is done, in thousandths, if that is known.
    pub thousandths: Option<u16>,
}

/// A job's side of [`Running`].
#[derive(Clone)]
pub struct Control {
    cancelled: watch::Receiver<bool>,
    progress: Arc<watch::Sender<Progress>>,
    lines: Sender<String>,
}

impl Control {
    pub fn is_cancelled(&self) -> bool {
        *self.cancelled.borrow() || self.cancelled.has_changed().is_err()
    }

    pub fn check(&self) -> Result<(), JobError> {
        match self.is_cancelled() {
            true => Err(JobError::cancelled()),
            false => Ok(()),
        }
    }

    /// Waits on this thread. If the job is cancelled, the work is dropped.
    pub fn wait<T>(&self, work: impl Future<Output = T>) -> Result<T, JobError> {
        let mut cancelled = self.cancelled.clone();
        let cancelled = pin!(async move {
            let _ = cancelled.wait_for(|cancelled| *cancelled).await;
        });
        match block_on(select(cancelled, pin!(work))) {
            Either::Left(_) => Err(JobError::cancelled()),
            Either::Right((result, _)) => Ok(result),
        }
    }

    pub fn progress(&self, change: impl FnOnce(&mut Progress)) {
        self.progress.send_modify(change);
    }

    /// Adds a line to what the job has to tell, such as the output of a
    /// program.
    pub fn line(&self, line: impl Into<String>) {
        let _ = self.lines.try_send(line.into());
    }
}

/// The jobs of this process whose threads haven't ended.
static ALIVE: Mutex<Vec<(u64, watch::Sender<bool>)>> = Mutex::new(Vec::new());
static ENDED: Condvar = Condvar::new();

fn alive() -> MutexGuard<'static, Vec<(u64, watch::Sender<bool>)>> {
    ALIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// On the list for as long as it exists.
struct Alive(u64);

impl Alive {
    fn new(cancel: &watch::Sender<bool>) -> Self {
        let mut jobs = alive();
        let id = jobs.last().map_or(0, |(id, _)| id + 1);
        jobs.push((id, cancel.clone()));
        Self(id)
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        alive().retain(|(id, _)| *id != self.0);
        ENDED.notify_all();
    }
}

/// Cancels every job of this process, and waits until they have cleaned up,
/// but not longer than `limit`. For the moment before the process ends, which
/// would leave behind files that are half written.
pub fn stop_all(limit: Duration) -> bool {
    let jobs = alive();
    for (_, cancel) in jobs.iter() {
        cancel.send_replace(true);
    }
    let ended = ENDED.wait_timeout_while(jobs, limit, |jobs| !jobs.is_empty());
    let (jobs, _) = ended.unwrap_or_else(PoisonError::into_inner);
    jobs.is_empty()
}

/// A job that is running. Dropping it cancels the job.
pub struct Running<T> {
    cancel: watch::Sender<bool>,
    progress: watch::Receiver<Progress>,
    lines: Receiver<String>,
    result: Receiver<Result<T, JobError>>,
}

impl<T: Send + 'static> Running<T> {
    /// Runs `work` on a thread of its own.
    pub fn start(work: impl FnOnce(&Control) -> Result<T, JobError> + Send + 'static) -> Self {
        let (cancel, cancelled) = watch::channel(false);
        let (progress_tx, progress) = watch::channel(Progress::default());
        let (lines_tx, lines) = unbounded();
        let (tx, result) = bounded(1);
        let control = Control {
            cancelled,
            progress: Arc::new(progress_tx),
            lines: lines_tx,
        };
        let alive = Alive::new(&cancel);
        let spawned = thread::Builder::new()
            .name("otterbase-job".into())
            .spawn(move || {
                let _alive = alive;
                let done = work(&control);
                let _ = tx.try_send(done);
            });
        // Without the thread, the result is a closed channel.
        drop(spawned);
        Self {
            cancel,
            progress,
            lines,
            result,
        }
    }
}

impl<T> Running<T> {
    pub fn cancel(&self) {
        self.cancel.send_replace(true);
    }

    /// Waits for news. `None` once the job has ended.
    pub async fn progress(&mut self) -> Option<Progress> {
        self.progress.changed().await.ok()?;
        Some(self.progress.borrow_and_update().clone())
    }

    /// Lines to show, in order. The channel closes when the job ends.
    pub fn lines(&self) -> &Receiver<String> {
        &self.lines
    }

    pub async fn result(&self) -> Result<T, JobError> {
        self.result.recv().await.unwrap_or_else(broken)
    }

    pub fn result_blocking(&self) -> Result<T, JobError> {
        self.result.recv_blocking().unwrap_or_else(broken)
    }
}

impl<T> Drop for Running<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn broken<T>(_: RecvError) -> Result<T, JobError> {
    Err(JobError::invalid(
        "The job stopped because of an error in Otterbase.",
    ))
}

/// Everything a job waits for comes through channels, so no runtime is needed.
fn block_on<T>(work: impl Future<Output = T>) -> T {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut work = pin!(work);
    loop {
        if let Poll::Ready(value) = work.as_mut().poll(&mut cx) {
            return value;
        }
        thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_progress_and_the_result() {
        let mut job = Running::start(|control| {
            control.line("hello");
            control.progress(|progress| progress.rows = 7);
            Ok(1)
        });
        assert_eq!(job.result_blocking(), Ok(1));
        assert_eq!(job.lines().recv_blocking(), Ok("hello".to_owned()));
        assert_eq!(block_on(job.progress()).unwrap().rows, 7);
        assert_eq!(block_on(job.progress()), None);
    }

    #[test]
    fn cancelling_ends_any_wait() {
        let job = Running::<()>::start(|control| control.wait(std::future::pending()));
        job.cancel();
        assert_eq!(job.result_blocking(), Err(JobError::cancelled()));
    }

    #[test]
    fn a_panic_is_an_error() {
        let job = Running::<()>::start(|_| panic!("expected in this test"));
        assert!(job.result_blocking().is_err());
    }
}
