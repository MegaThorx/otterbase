//! What the page shows: the jobs, how they went, and when they run next.

use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{prelude::*, *};
use otterbase_store::{RunState, Schedule, ScheduleRun, Store, StoreError};
use uuid::Uuid;

use crate::{
    schedule::system::{self, System},
    state::{State, notices},
    ui,
};

/// How often to look for failures while the app is open.
const LOOK: Duration = Duration::from_secs(60);

pub struct Scheduler {
    system: Arc<dyn System>,
    /// `None` in tests.
    locks: Option<PathBuf>,
    pub jobs: Vec<Schedule>,
    pub last: HashMap<Uuid, ScheduleRun>,
    next: HashMap<Uuid, SystemTime>,
    /// Why nothing starts by itself.
    pub problem: Option<SharedString>,
    pub hint: Option<SharedString>,
    /// Whether the jobs were read.
    pub is_ready: bool,
    reading: Task<()>,
    syncing: Task<()>,
}

struct Shared(Entity<Scheduler>);

impl Global for Shared {}

#[cfg(not(test))]
fn native() -> (Arc<dyn System>, Option<PathBuf>) {
    let folder = otterbase_store::data_dir();
    let locks = folder.as_deref().map(crate::schedule::lock_folder);
    (system::native(folder), locks)
}

/// Never the system or the files of whoever runs the tests.
#[cfg(test)]
fn native() -> (Arc<dyn System>, Option<PathBuf>) {
    (Arc::new(system::fake::Fake::default()), None)
}

pub fn scheduler(cx: &mut App) -> Entity<Scheduler> {
    if let Some(shared) = cx.try_global::<Shared>() {
        return shared.0.clone();
    }
    let (system, locks) = native();
    let scheduler = cx.new(|_| Scheduler {
        system,
        locks,
        jobs: Vec::new(),
        last: HashMap::new(),
        next: HashMap::new(),
        problem: None,
        hint: None,
        is_ready: false,
        reading: Task::ready(()),
        syncing: Task::ready(()),
    });
    cx.set_global(Shared(scheduler.clone()));
    scheduler
}

/// Tells what went wrong since the last time, and lets the system know where
/// the program is now.
pub fn start(cx: &mut App) {
    scheduler(cx).update(cx, |this, cx| {
        this.refresh(cx);
        this.sync(cx);
    });
    let store = State::global(cx).store.clone();
    cx.spawn(async move |cx| {
        loop {
            tell_failures(&store, cx).await;
            cx.background_executor().timer(LOOK).await;
        }
    })
    .detach();
}

/// One notice for all of them.
async fn tell_failures(store: &Store, cx: &mut AsyncApp) {
    let Ok(failed) = store.schedules().unseen().recv().await else {
        return;
    };
    if failed.is_empty() {
        return;
    }
    let jobs = store.schedules().list().recv().await.unwrap_or_default();
    let name = |run: &ScheduleRun| {
        let job = jobs.iter().find(|job| job.id == run.schedule);
        job.map_or("A job", |job| job.plan.name.as_str()).to_owned()
    };
    let title = match &failed[..] {
        [one] if one.state == RunState::Partial => format!("“{}” is only done in part", name(one)),
        [one] => format!("“{}” failed", name(one)),
        many => format!("{} runs of scheduled jobs had problems", many.len()),
    };
    let mut message = match &failed[..] {
        [one] => format!("{}: {}", ui::moment(one.started), one.summary),
        many => {
            let lines = many.iter().take(3);
            let lines = lines.map(|run| format!("{}: {}", name(run), run.summary));
            lines.collect::<Vec<_>>().join("\n")
        }
    };
    message.push_str("\nYou find more in the menu Data, under “Scheduled jobs”.");
    cx.update(|cx| notices::error(title, message, cx));
    let seen = failed.iter().map(|run| run.id).collect();
    let _ = store.schedules().mark_seen(seen).recv().await;
}

/// Ends the runs in the list that nothing works on any more.
async fn end_lost(store: &Store, locks: &Path, runs: &[ScheduleRun]) -> Result<bool, StoreError> {
    let mut has_changed = false;
    for run in runs.iter().filter(|run| run.state == RunState::Running) {
        let Ok(file) = File::open(locks.join(format!("{}.lock", run.schedule))) else {
            continue;
        };
        // Whoever runs it holds this until the end.
        if file.try_lock().is_ok() {
            let why = "It was cut off, for example because the computer was switched off.";
            store.schedules().end_lost(run.schedule, why).recv().await?;
            has_changed = true;
        }
    }
    Ok(has_changed)
}

impl Scheduler {
    /// When a job starts by itself, if it does.
    pub fn next(&self, job: &Schedule) -> Option<SystemTime> {
        let next = self.next.get(&job.id).copied();
        next.filter(|next| !job.is_paused && *next > SystemTime::now())
            .or_else(|| {
                let starts = !job.is_paused && self.problem.is_none();
                starts
                    .then(|| crate::schedule::next_run(&job.plan))
                    .flatten()
            })
    }

    /// Reads the store again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let store = State::global(cx).store.clone();
        let locks = self.locks.clone();
        let read = cx.background_spawn(async move {
            let jobs = store.schedules().list().recv().await?;
            let mut last = store.schedules().last_runs().recv().await?;
            if let Some(locks) = locks
                && end_lost(&store, &locks, &last).await?
            {
                last = store.schedules().last_runs().recv().await?;
            }
            Ok::<_, StoreError>((jobs, last))
        });
        self.reading = cx.spawn(async move |this, cx| {
            // The shell tells about a store that doesn't work.
            let Ok((jobs, last)) = read.await else { return };
            let _ = this.update(cx, |this, cx| {
                let last: HashMap<_, _> = last.into_iter().map(|run| (run.schedule, run)).collect();
                if this.jobs != jobs || this.last != last || !this.is_ready {
                    this.is_ready = true;
                    (this.jobs, this.last) = (jobs, last);
                    cx.notify();
                }
            });
        });
    }

    /// Lets the system know about every job.
    pub fn sync(&mut self, cx: &mut Context<Self>) {
        let store = State::global(cx).store.clone();
        let system = self.system.clone();
        let work = cx.background_spawn(async move {
            let jobs = store.schedules().list().recv().await;
            let known = store.schedules().ids().recv().await;
            let (jobs, known) = match (jobs, known) {
                (Ok(jobs), Ok(known)) => (jobs, known),
                (Err(error), _) | (_, Err(error)) => return Err(error.to_string()),
            };
            // Whoever has no jobs pays nothing for them.
            if known.is_empty() && system.installed().is_ok_and(|ids| ids.is_empty()) {
                return Ok((HashMap::new(), None));
            }
            if let Some(problem) = system.problem() {
                return Err(problem);
            }
            system::sync(&*system, &jobs, &known)?;
            Ok((system.next_runs()?, system.hint()))
        });
        self.syncing = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((next, hint)) => {
                        this.next = next;
                        this.hint = hint.map(Into::into);
                        this.problem = None;
                    }
                    Err(problem) => this.problem = Some(problem.into()),
                }
                cx.notify();
            });
        });
    }

    fn changed<T: Send + 'static>(
        &mut self,
        reply: otterbase_store::Reply<T>,
        cx: &mut Context<Self>,
    ) {
        // The store works through its requests in order, so what is read next
        // has the change already.
        notices::report(reply, cx);
        self.refresh(cx);
        self.sync(cx);
    }

    pub fn save(&mut self, job: &Schedule, cx: &mut Context<Self>) {
        let reply = State::global(cx).store.schedules().save(job);
        self.changed(reply, cx);
    }

    pub fn pause(&mut self, id: Uuid, is_paused: bool, cx: &mut Context<Self>) {
        let job = self.jobs.iter_mut().find(|job| job.id == id);
        if let Some(job) = job {
            job.is_paused = is_paused;
            let job = job.clone();
            self.save(&job, cx);
            cx.notify();
        }
    }

    pub fn delete(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.jobs.retain(|job| job.id != id);
        let reply = State::global(cx).store.schedules().delete(id);
        self.changed(reply, cx);
        cx.notify();
    }

    pub fn is_running(&self, id: Uuid) -> bool {
        let last = self.last.get(&id);
        last.is_some_and(|run| run.state == RunState::Running)
    }

    /// Runs it in a program of its own, as the system does, so that it goes on
    /// if this window is closed.
    pub fn run_now(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let started = cx.background_spawn(async move { start_program(id) });
        cx.spawn(async move |this, cx| {
            let started = started.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = started {
                    notices::error("The job can't be started", error, cx);
                }
                this.refresh(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
fn start_program(_: Uuid) -> Result<(), String> {
    Ok(())
}

#[cfg(not(test))]
fn start_program(id: Uuid) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let program = system::Program::current()?;
    let mut command = Command::new(&program.path);
    command
        .args(["schedule", "run", &id.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        // Ctrl+C in the console that this was started from isn't for the job.
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        std::os::windows::process::CommandExt::creation_flags(
            &mut command,
            CREATE_NEW_PROCESS_GROUP,
        );
    }
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    // Somebody has to wait for it, or it stays in the list of processes. How
    // it went is in the store.
    let wait = move || drop(child.wait());
    let name = "scheduled job".to_owned();
    let waiting = std::thread::Builder::new().name(name).spawn(wait);
    waiting.map(drop).map_err(|error| error.to_string())
}
