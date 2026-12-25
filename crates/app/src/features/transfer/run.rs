//! Runs jobs, and remembers what became of them.

use std::{
    rc::Rc,
    time::{Instant, SystemTime},
};

use gpui_kit::{assets::IconName, component::WindowExt as _, prelude::*, *};
use otterbase_core::{
    Connection,
    catalog::{Introspect, Schemas},
    transfer::{ErrorKind, Job, JobError, Progress, Report, Running},
};
use uuid::Uuid;

use crate::{
    features::{schedule, table_data},
    guard, shell,
    state::{State, jobs, jobs::JobHandle, notices},
    ui,
};

/// The oldest go first.
const KEPT: usize = 50;
const MAX_LINES: usize = 5_000;

/// Everything that ran since the app was started.
pub struct Log {
    pub entries: Vec<Entry>,
    next: u64,
    _jobs: Subscription,
}

pub struct Entry {
    pub id: u64,
    /// In [`Jobs`](jobs::Jobs), while it runs.
    pub job: Option<u64>,
    pub title: SharedString,
    pub connection: SharedString,
    pub started: SystemTime,
    pub state: EntryState,
    /// What programs said, and what the user should know.
    pub lines: Vec<SharedString>,
    /// Names the notice about it.
    trouble: Uuid,
    again: Option<Again>,
}

/// Opens the dialog that a job came from, with everything as it was, and says
/// there what went wrong.
pub type Again = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;

/// What a dialog says that was opened again. Nothing went wrong if the user
/// stopped it.
pub fn problem(text: SharedString) -> Option<SharedString> {
    (!text.is_empty()).then_some(text)
}

/// Does this for the form of a dialog.
pub fn again<T: 'static>(
    cx: &Context<T>,
    open: fn(Entity<T>, &mut Window, &mut App),
    prepare: fn(&mut T, SharedString, &mut Window, &mut Context<T>),
) -> Option<Again> {
    let form = cx.entity();
    Some(Rc::new(move |problem, window, cx| {
        form.update(cx, |form, cx| {
            prepare(form, problem, window, cx);
            cx.notify();
        });
        open(form.clone(), window, cx);
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryState {
    Running(SharedString),
    Done(SharedString),
    /// Some of it was left out.
    Partial(SharedString),
    Failed(SharedString),
    Cancelled,
}

struct Shared(Entity<Log>);

impl Global for Shared {}

pub fn log(cx: &mut App) -> Entity<Log> {
    if let Some(log) = cx.try_global::<Shared>() {
        return log.0.clone();
    }
    let jobs = State::global(cx).jobs.clone();
    let log = cx.new(|cx| Log {
        entries: Vec::new(),
        next: 0,
        _jobs: cx.subscribe(&jobs, |log: &mut Log, jobs, _, cx| {
            // A job that was stopped can't say so itself.
            for entry in &mut log.entries {
                let is_job = |job: &jobs::Job| Some(job.id) == entry.job;
                let is_gone = entry.job.is_some() && !jobs.read(cx).running().iter().any(is_job);
                if is_gone && entry.is_running() {
                    entry.state = EntryState::Cancelled;
                    cx.notify();
                }
            }
        }),
    });
    cx.set_global(Shared(log.clone()));
    log
}

pub fn is_running(cx: &App) -> bool {
    let shared = cx.try_global::<Shared>();
    shared.is_some_and(|shared| shared.0.read(cx).entries.iter().any(Entry::is_running))
}

impl Log {
    fn add(
        &mut self,
        title: SharedString,
        connection: SharedString,
        again: Option<Again>,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.next += 1;
        if self.entries.len() >= KEPT
            && let Some(old) = self.entries.iter().position(|entry| !entry.is_running())
        {
            self.entries.remove(old);
        }
        self.entries.push(Entry {
            id: self.next,
            job: None,
            title,
            connection,
            started: SystemTime::now(),
            state: EntryState::Running("Starting".into()),
            lines: Vec::new(),
            trouble: Uuid::new_v4(),
            again,
        });
        cx.notify();
        self.next
    }

    fn change(&mut self, id: u64, cx: &mut Context<Self>, change: impl FnOnce(&mut Entry)) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
            change(entry);
            cx.notify();
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.entries.retain(Entry::is_running);
        cx.notify();
    }
}

impl Entry {
    pub fn is_running(&self) -> bool {
        matches!(self.state, EntryState::Running(_))
    }

    /// Opens its dialog again, if it has one and there is a reason to.
    pub fn again(&self) -> Option<notices::Again> {
        let problem = match &self.state {
            EntryState::Failed(problem) => problem.clone(),
            EntryState::Cancelled => SharedString::default(),
            _ => return None,
        };
        let (again, trouble) = (self.again.clone()?, self.trouble);
        Some(Rc::new(move |window, cx| {
            notices::over(trouble, cx);
            again(problem.clone(), window, cx);
        }))
    }

    fn say(&mut self, lines: impl IntoIterator<Item = String>) {
        self.lines.extend(lines.into_iter().map(SharedString::from));
        let extra = self.lines.len().saturating_sub(MAX_LINES);
        self.lines.drain(..extra);
    }
}

/// The next job goes on a schedule instead of running.
struct Scheduled;

impl Global for Scheduled {}

/// The buttons of a dialog whose `submit` ends in [`run`]. One of them puts
/// the same job on a schedule.
pub fn footer(ok: &'static str, submit: impl Fn(&mut App) -> bool + 'static) -> ui::Footer {
    ui::dialog_footer(ok).left(schedule_button(submit))
}

/// Puts the job of a form on a schedule instead of running it. Goes to the
/// bottom left.
pub fn schedule_button(submit: impl Fn(&mut App) -> bool + 'static) -> impl IntoElement {
    ui::ghost_button("schedule", "Schedule…")
        .icon(IconName::Clock)
        .tooltip("Do this by itself at certain times")
        .on_click(move |_, window, cx| {
            cx.set_global(Scheduled);
            if submit(cx) {
                window.close_dialog(cx);
            } else {
                cx.remove_global::<Scheduled>();
            }
        })
}

/// Whether the dialog is asked for a job to put on a schedule.
pub fn is_scheduled(cx: &App) -> bool {
    cx.has_global::<Scheduled>()
}

/// Runs a job once the user agrees, and tells how it went.
pub fn run(
    title: impl Into<SharedString>,
    connection: Uuid,
    mut job: Job,
    again: Option<Again>,
    cx: &mut App,
) {
    if is_scheduled(cx) {
        cx.remove_global::<Scheduled>();
        return schedule::add(connection, job, cx);
    }
    let shows_output = matches!(job, Job::Backup(_) | Job::Restore(_));
    let changes = match &job {
        Job::Import(job) => Some(job.table.schema.clone()),
        Job::Restore(_) | Job::CompareSchemas(_) => Some(String::new()),
        Job::Copy(job) => match &job.copy.tables[..] {
            [table] => Some(table.to.schema.clone()),
            _ => Some(String::new()),
        },
        _ => None,
    };
    let filled = match &job {
        Job::Import(job) => Some(job.table.clone()),
        Job::Generate(job) => Some(job.table.clone()),
        _ => None,
    };
    // It is only read from, so nobody has to agree.
    let other = job.other().map(|other| other.connection);
    let other = other.map(|other| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.open(other, cx))
    });
    start(
        title.into(),
        connection,
        shows_output,
        again,
        cx,
        async move |opened: Connection, cx| {
            if let Some(connection) = other {
                let connection = connection.recv().await.map_err(|_| closed())?;
                let connection =
                    connection.map_err(|e| JobError::new(ErrorKind::Connection, e.message))?;
                if let Some(other) = job.other() {
                    other.give(connection);
                }
            }
            let (asked, used) = (job.clone(), opened.clone());
            // This can read a file, or start a program.
            let sql = Running::start(move |control| asked.sql(&used, control));
            let sql = sql.result().await?;
            if !cx.update(|cx| guard::allows(connection, &sql, cx)).await {
                return Ok(None);
            }
            Ok(Some(job.start(opened)))
        },
        move |_, cx| {
            if let Some(table) = filled {
                table_data::read_again(connection, &table, cx);
            }
            // What the tree shows is no longer all there is.
            let Some(schema) = &changes else { return };
            let what = match schema.is_empty() {
                // A restore can bring extensions along.
                true => Introspect {
                    schemas: Schemas::User,
                    server_objects: true,
                    ..Introspect::default()
                },
                false => Introspect::schema(schema.clone()),
            };
            let catalogs = State::global(cx).catalogs.clone();
            catalogs.update(cx, |catalogs, cx| catalogs.read(connection, what, cx));
        },
    );
}

/// Runs work that somebody has prepared, once the user agrees to `sql`. `seen`
/// says that they have just had all of it before them.
pub fn run_prepared(
    title: impl Into<SharedString>,
    connection: Uuid,
    (sql, seen): (String, bool),
    begin: impl FnOnce(Connection) -> Running<Report> + 'static,
    done: impl FnOnce(bool, &mut App) + 'static,
    cx: &mut App,
) {
    start(
        title.into(),
        connection,
        false,
        None,
        cx,
        async move |opened: Connection, cx| {
            let allowed = cx.update(|cx| match seen {
                true => guard::allows_seen(connection, &sql, cx),
                false => guard::allows(connection, &sql, cx),
            });
            Ok(allowed.await.then(|| begin(opened)))
        },
        done,
    );
}

fn closed() -> JobError {
    JobError::new(ErrorKind::Connection, "The connection was closed.")
}

/// Runs work that needs no connection and changes nothing in a database.
pub fn run_local(
    title: impl Into<SharedString>,
    connection: SharedString,
    begin: impl FnOnce() -> Running<Report> + 'static,
    again: Option<Again>,
    cx: &mut App,
) {
    let title = title.into();
    let id = log(cx).update(cx, |log, cx| log.add(title.clone(), connection, again, cx));
    let job = jobs::start(title.clone(), cx, async move |handle, cx| {
        let result = watch(begin(), id, &handle, cx).await;
        finish(id, &title, result, cx);
        Ok::<_, JobError>(())
    });
    attach(id, job, cx);
}

fn start(
    title: SharedString,
    connection: Uuid,
    shows_output: bool,
    again: Option<Again>,
    cx: &mut App,
    begin: impl AsyncFnOnce(Connection, &mut AsyncApp) -> Result<Option<Running<Report>>, JobError>
    + 'static,
    done: impl FnOnce(bool, &mut App) + 'static,
) {
    let connections = State::global(cx).connections.clone();
    let name = connections.read(cx).profile(connection);
    let name = name.map_or(SharedString::default(), |profile| {
        profile.name.clone().into()
    });
    let id = log(cx).update(cx, |log, cx| log.add(title.clone(), name, again, cx));
    let opened = connections.update(cx, |connections, cx| connections.open(connection, cx));
    let job = jobs::start(title.clone(), cx, async move |handle, cx| {
        let result = async {
            let opened = opened.recv().await.map_err(|_| closed())?;
            let opened =
                opened.map_err(|error| JobError::new(ErrorKind::Connection, error.message))?;
            let Some(running) = begin(opened, cx).await? else {
                return Err(JobError::new(ErrorKind::Cancelled, "It didn't start."));
            };
            if shows_output {
                show_panel(cx);
            }
            watch(running, id, &handle, cx).await
        }
        .await;
        let is_over = !matches!(&result, Err(error) if error.kind == ErrorKind::Cancelled);
        let is_done = result.is_ok();
        finish(id, &title, result, cx);
        if is_over {
            cx.update(|cx| done(is_done, cx));
        }
        Ok::<_, JobError>(())
    });
    attach(id, job, cx);
}

fn attach(id: u64, job: u64, cx: &mut App) {
    jobs::ask_before_quitting(job, cx);
    log(cx).update(cx, |log, cx| {
        log.change(id, cx, |entry| entry.job = Some(job));
    });
}

fn show_panel(cx: &mut AsyncApp) {
    cx.update(|cx| {
        if let Some(window) = shell::window(cx) {
            let _ = window.update(cx, |_, window, cx| {
                shell::show_tool::<super::panel::Transfers>(window, cx);
            });
        }
    });
}

/// `Reading orders · 12,000 rows · 40 %`.
fn describe(progress: &Progress) -> String {
    let mut parts = Vec::new();
    if !progress.step.is_empty() {
        parts.push(progress.step.clone());
    }
    if progress.rows > 0 {
        parts.push(ui::count(progress.rows as usize, "row", "rows"));
    }
    if let Some(done) = progress.thousandths {
        parts.push(format!("{} %", done / 10));
    }
    parts.join(" · ")
}

async fn watch(
    mut running: Running<Report>,
    id: u64,
    handle: &JobHandle,
    cx: &mut AsyncApp,
) -> Result<Report, JobError> {
    let log = cx.update(log);
    let lines = running.lines().clone();
    let mut shown: Option<Instant> = None;
    loop {
        let progress = running.progress().await;
        let new: Vec<_> = std::iter::from_fn(|| lines.try_recv().ok()).collect();
        if !new.is_empty() {
            log.update(cx, |log, cx| log.change(id, cx, |entry| entry.say(new)));
        }
        let Some(progress) = progress else { break };
        // Faster than anyone can read would only cost frames.
        if shown.is_some_and(|shown| shown.elapsed().as_millis() < 80) {
            continue;
        }
        shown = Some(Instant::now());
        let detail = SharedString::from(describe(&progress));
        let share = progress.thousandths.map(|done| f32::from(done) / 1000.);
        handle.report(share, detail.clone(), cx);
        log.update(cx, |log, cx| {
            log.change(id, cx, |entry| entry.state = EntryState::Running(detail));
        });
    }
    running.result().await
}

/// A notice has only room for a few lines.
fn add_first(message: &mut String, notes: &[String]) {
    for note in notes.iter().take(3) {
        message.push_str(&format!("\n{note}"));
    }
    if notes.len() > 3 {
        message.push_str("\nThe rest is in the panel “Transfers”.");
    }
}

fn finish(id: u64, title: &SharedString, result: Result<Report, JobError>, cx: &mut AsyncApp) {
    let title = title.clone();
    cx.update(|cx| {
        let (state, notes) = match result {
            Ok(report) => {
                let summary = SharedString::from(report.summary);
                let state = match report.is_partial {
                    true => EntryState::Partial(summary),
                    false => EntryState::Done(summary),
                };
                (state, report.notes)
            }
            Err(error) if error.kind == ErrorKind::Cancelled => (EntryState::Cancelled, Vec::new()),
            Err(error) => {
                let mut lines = error.message.lines().map(str::to_owned);
                let summary = lines.next().unwrap_or_default();
                (EntryState::Failed(summary.into()), lines.collect())
            }
        };
        let log = log(cx);
        let again = log.update(cx, |log, cx| {
            let mut again = (Uuid::nil(), None);
            log.change(id, cx, |entry| {
                entry.state = state.clone();
                entry.say(notes.clone());
                again = (entry.trouble, entry.again());
                if matches!(state, EntryState::Done(_) | EntryState::Partial(_)) {
                    entry.again = None;
                }
            });
            again
        });
        let with_notes = |summary: &SharedString| {
            let mut message = summary.to_string();
            add_first(&mut message, &notes);
            message
        };
        match &state {
            EntryState::Done(summary) | EntryState::Partial(summary) => {
                notices::info(title, with_notes(summary), cx);
            }
            EntryState::Failed(summary) => {
                let (trouble, again) = again;
                notices::error_again(trouble, title, with_notes(summary), again, cx);
            }
            EntryState::Running(_) | EntryState::Cancelled => {}
        }
    });
}

/// For the tests of the dialogs.
#[cfg(test)]
pub mod testing {
    use otterbase_core::{Connection, ConnectionProfile, parse_url};
    use uuid::Uuid;

    use super::{EntryState, log};
    use crate::{
        state::State,
        tests::{TestApp, connect, connect_to},
    };

    /// A schema of its own, removed at the end of [`finish`].
    pub fn start(app: &mut TestApp, sql: &str) -> Option<(Uuid, String)> {
        let id = connect(app)?;
        Some(start_in(id, app, sql))
    }

    /// On the server that a variable names.
    pub fn start_on(server: &str, app: &mut TestApp, sql: &str) -> Option<(Uuid, String)> {
        let Ok(url) = std::env::var(server) else {
            eprintln!("skipped: {server} is not set");
            return None;
        };
        let params = parse_url(&url).unwrap().0;
        let id = connect_to(app, ConnectionProfile::new(params));
        Some(start_in(id, app, sql))
    }

    fn start_in(id: Uuid, app: &mut TestApp, sql: &str) -> (Uuid, String) {
        let schema = format!("transfer_{}", Uuid::new_v4().simple());
        let sql = sql.replace("$schema", &schema);
        execute(app, id, &format!("create schema {schema}; {sql}"));
        (id, schema)
    }

    pub fn finish(app: &mut TestApp, id: Uuid, schema: &str) {
        let cascade = match connection(app, id).capabilities().transactional_ddl {
            true => " cascade",
            false => "",
        };
        execute(app, id, &format!("drop schema {schema}{cascade}"));
    }

    fn connection(app: &mut TestApp, id: Uuid) -> Connection {
        app.update(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            connections.connection(id).cloned().unwrap()
        })
    }

    pub fn execute(app: &mut TestApp, id: Uuid, sql: &str) {
        let session = connection(app, id).open_session();
        let session = session.recv_blocking().unwrap().unwrap();
        for part in sql.split("; ").filter(|part| !part.trim().is_empty()) {
            futures_lite::future::block_on(session.fetch(part)).unwrap();
        }
    }

    /// Waits for the job that was started last.
    #[track_caller]
    pub fn outcome(app: &mut TestApp) -> EntryState {
        let state =
            |cx: &mut gpui_kit::App| log(cx).read(cx).entries.last().map(|e| e.state.clone());
        app.wait(|_, cx| !matches!(state(cx), None | Some(EntryState::Running(_))));
        app.update(|_, cx| state(cx)).unwrap()
    }
}
