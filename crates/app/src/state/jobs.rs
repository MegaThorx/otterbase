//! Work that takes a while, shown in the status bar with a way to stop it.

use std::fmt::Display;

use gpui_kit::{App, AsyncApp, Context, EventEmitter, SharedString, Task, WeakEntity};

use super::{
    State, notices,
    work::{self, Work},
};

#[derive(Default)]
pub struct Jobs {
    running: Vec<Job>,
    next: u64,
}

pub enum JobsEvent {
    /// A job started, made progress, or ended.
    Changed,
}

impl EventEmitter<JobsEvent> for Jobs {}

pub struct Job {
    pub id: u64,
    pub title: SharedString,
    pub detail: SharedString,
    /// Between 0 and 1, if it is known.
    pub progress: Option<f32>,
    /// Quitting asks first. See [`ask_before_quitting`].
    pub asks: bool,
    /// Dropping it stops the job.
    _work: Task<()>,
    _busy: Work,
}

/// Lets a job say how far it is.
#[derive(Clone)]
pub struct JobHandle {
    id: u64,
    jobs: WeakEntity<Jobs>,
}

impl JobHandle {
    pub fn report(
        &self,
        progress: Option<f32>,
        detail: impl Into<SharedString>,
        cx: &mut AsyncApp,
    ) {
        let _ = self.jobs.update(cx, |jobs, cx| {
            if let Some(job) = jobs.running.iter_mut().find(|job| job.id == self.id) {
                job.progress = progress;
                job.detail = detail.into();
                cx.emit(JobsEvent::Changed);
            }
        });
    }
}

/// Starts a job. An error it returns is shown to the user.
///
/// `run` runs on the interface thread between its waits, so anything heavy
/// goes to [`Core::spawn`](otterbase_core::Core::spawn) or
/// `cx.background_spawn`. Cancelling drops it at its next wait, which also
/// cancels the queries and [`Pending`](otterbase_core::Pending) results it
/// holds.
pub fn start<E: Display>(
    title: impl Into<SharedString>,
    cx: &mut App,
    run: impl AsyncFnOnce(JobHandle, &mut AsyncApp) -> Result<(), E> + 'static,
) -> u64 {
    let title = title.into();
    let jobs = State::global(cx).jobs.clone();
    jobs.update(cx, |jobs, cx| {
        let id = jobs.next;
        jobs.next += 1;
        let handle = JobHandle {
            id,
            jobs: cx.weak_entity(),
        };
        let name = title.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = run(handle, cx).await;
            let running = this.update(cx, |jobs, cx| jobs.remove(id, cx)).is_ok();
            // Work also fails because the app is closing.
            if let Err(error) = result
                && running
            {
                cx.update(|cx| notices::error(name, error.to_string(), cx));
            }
        });
        jobs.running.push(Job {
            id,
            title,
            detail: SharedString::default(),
            progress: None,
            asks: false,
            _work: task,
            _busy: work::start(cx),
        });
        cx.emit(JobsEvent::Changed);
        id
    })
}

/// For a job that would leave something half done, or for nothing.
pub fn ask_before_quitting(id: u64, cx: &mut App) {
    let jobs = State::global(cx).jobs.clone();
    jobs.update(cx, |jobs, _| {
        if let Some(job) = jobs.running.iter_mut().find(|job| job.id == id) {
            job.asks = true;
        }
    });
}

impl Jobs {
    pub fn running(&self) -> &[Job] {
        &self.running
    }

    pub fn cancel(&mut self, id: u64, cx: &mut Context<Self>) {
        self.remove(id, cx);
    }

    fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        self.running.retain(|job| job.id != id);
        cx.emit(JobsEvent::Changed);
    }
}
