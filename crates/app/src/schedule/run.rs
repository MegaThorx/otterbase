//! Runs a job once, and takes down how it went.

use std::{
    collections::HashMap,
    fs::{self, File, TryLockError},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use async_channel::Receiver;
use futures_lite::future::{block_on, or};
use otterbase_core::{
    ConnectErrorKind, Connection, Core, Remember,
    mail::{Mail, attachable, send},
    schedule::{Attach, Plan, Step, Written, is_unchanged, remove, written},
    transfer::{ErrorKind, IfExists, Job, JobError, Report, Running, Target, is_folder},
};
use otterbase_store::{RunState, Schedule, SecretError, Store, StoreError, Vault};
use uuid::Uuid;

use super::{MailSettings, Need, Work};
use crate::{cli::tell, ui};

/// How often the page sees how far a run is.
const PULSE: Duration = Duration::from_millis(700);
/// Lines that a log keeps at most.
const MAX_LINES: usize = 2_000;
/// Runs whose files are remembered although none is ever deleted, so that a
/// job may still replace its own.
const REMEMBERED: usize = 500;

/// Where jobs that run leave their locks.
pub fn lock_folder(data: &Path) -> PathBuf {
    data.join("locks")
}

/// Everything a job needs to run without anybody there.
pub struct Runner<'a> {
    pub core: &'a Core,
    pub store: &'a Store,
    /// Must never ask anybody.
    pub vault: &'a Vault,
    pub locks: PathBuf,
    /// Hears when the system wants the program to end.
    pub interrupted: Receiver<()>,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub state: RunState,
    /// One of the command line.
    pub code: u8,
    pub summary: String,
}

/// Why a step failed, and with which code.
struct Broken {
    code: u8,
    message: String,
    is_cancelled: bool,
}

impl Broken {
    fn new(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            is_cancelled: false,
        }
    }
}

/// The codes that `otterbase --help` lists.
pub mod code {
    pub const DATABASE: u8 = 1;
    pub const USAGE: u8 = 2;
    pub const CONNECTION: u8 = 3;
    pub const REFUSED: u8 = 4;
    pub const FILE: u8 = 5;
    pub const DATA: u8 = 6;
    pub const PROGRAM: u8 = 7;
    pub const PARTIAL: u8 = 8;
    pub const KEYCHAIN: u8 = 9;
    pub const BUSY: u8 = 10;
    pub const CANCELLED: u8 = 130;

    pub fn of(kind: otterbase_core::transfer::ErrorKind) -> u8 {
        use otterbase_core::transfer::ErrorKind;
        match kind {
            ErrorKind::Database => DATABASE,
            ErrorKind::Invalid => USAGE,
            ErrorKind::Connection => CONNECTION,
            ErrorKind::Refused => REFUSED,
            ErrorKind::File | ErrorKind::Closed => FILE,
            ErrorKind::Data => DATA,
            ErrorKind::Program => PROGRAM,
            ErrorKind::Cancelled => CANCELLED,
        }
    }
}

impl From<JobError> for Broken {
    fn from(error: JobError) -> Self {
        Self {
            code: code::of(error.kind),
            message: error.message,
            is_cancelled: error.kind == ErrorKind::Cancelled,
        }
    }
}

/// What a run has to tell, and where.
struct Log<'a> {
    store: &'a Store,
    run: i64,
    lines: Vec<String>,
    told: Instant,
}

impl Log<'_> {
    fn say(&mut self, line: impl Into<String>) {
        let line = line.into();
        tell(&line);
        self.lines.push(line);
        if self.lines.len() > MAX_LINES {
            // The start tells what this is, the end what went wrong.
            self.lines.drain(100..200);
        }
    }

    fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Tells the page how far it is, but not all the time.
    fn progress(&mut self, summary: &str) {
        if self.told.elapsed() >= PULSE {
            self.told = Instant::now();
            // The next one says it again if this fails.
            drop(
                self.store
                    .schedules()
                    .progress(self.run, summary, &self.text()),
            );
        }
    }
}

fn unreadable(error: StoreError) -> Ended {
    Ended {
        state: RunState::Failed,
        code: code::FILE,
        summary: error.to_string(),
    }
}

impl Runner<'_> {
    /// Runs the job with this number, however it was started.
    pub fn run(&self, id: Uuid, by_hand: bool) -> Ended {
        self.try_run(id, by_hand).unwrap_or_else(unreadable)
    }

    fn try_run(&self, id: Uuid, by_hand: bool) -> Result<Ended, StoreError> {
        let schedules = self.store.schedules();
        let Some(schedule) = schedules.get(id).recv_blocking()? else {
            return Ok(Ended {
                state: RunState::Failed,
                code: code::USAGE,
                summary: "There is no such job.".into(),
            });
        };
        if schedule.is_paused && !by_hand {
            return Ok(Ended {
                state: RunState::Skipped,
                code: 0,
                summary: "The job is paused.".into(),
            });
        }
        // The lock goes away with the process, whatever happens to it.
        let Some(_lock) = self.lock(id)? else {
            let summary = "Left out, because the run before it wasn't over.";
            let skipped = schedules.begin(id, by_hand, RunState::Skipped, summary);
            skipped.recv_blocking()?;
            return Ok(Ended {
                state: RunState::Skipped,
                code: code::BUSY,
                summary: summary.into(),
            });
        };
        let lost = "It was cut off, for example because the computer was switched off.";
        schedules.end_lost(id, lost).recv_blocking()?;
        let begun = schedules.begin(id, by_hand, RunState::Running, "Starting");
        let run = begun.recv_blocking()?;
        let started = SystemTime::now();
        let mut log = Log {
            store: self.store,
            run,
            lines: Vec::new(),
            told: Instant::now(),
        };
        let (mut ended, files) = self.steps(&schedule, run, &mut log);
        if let Err(problem) = self.mail(&schedule.plan, &ended, started, &files, &log) {
            log.say(format!("The mail wasn't sent. {problem}"));
            if ended.state == RunState::Done {
                ended.state = RunState::Partial;
                ended.code = code::PARTIAL;
                ended.summary = format!("{}, but the mail wasn't sent", ended.summary);
            }
        }
        let finished = schedules.finish(run, ended.state, &ended.summary, &log.text());
        finished.recv_blocking()?;
        Ok(ended)
    }

    /// `None` if the job is running already.
    fn lock(&self, id: Uuid) -> Result<Option<File>, StoreError> {
        fs::create_dir_all(&self.locks)?;
        let path = self.locks.join(format!("{id}.lock"));
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn steps(&self, schedule: &Schedule, run: i64, log: &mut Log) -> (Ended, Vec<PathBuf>) {
        let plan = &schedule.plan;
        let mut open = HashMap::new();
        let mut files = Vec::new();
        let mut broken: Option<Broken> = None;
        let (mut summaries, mut is_partial) = (Vec::new(), false);
        for (ix, step) in plan.steps.iter().enumerate() {
            let title = format!("{} on {}", step.title(), step.connection_name);
            log.say(match plan.steps.len() {
                1 => title.clone(),
                count => format!("{} of {count}: {title}", ix + 1),
            });
            match self.step(schedule, step, run, &mut open, log) {
                Ok(report) => {
                    for note in &report.notes {
                        log.say(format!("  {note}"));
                    }
                    log.say(format!("  {}", report.summary));
                    is_partial |= report.is_partial;
                    files.extend(report.files);
                    summaries.push(report.summary);
                }
                Err(error) => {
                    log.say(format!("  {}", error.message));
                    let stops = error.is_cancelled || !plan.go_on;
                    // The first is what matters most.
                    broken.get_or_insert(error);
                    if stops {
                        let left = plan.steps.len() - ix - 1;
                        if left > 0 {
                            let left = ui::count(left, "step was", "steps were");
                            log.say(format!("{left} left out."));
                        }
                        break;
                    }
                }
            }
        }
        let ended = match broken {
            Some(broken) => Ended {
                state: RunState::Failed,
                code: broken.code,
                summary: broken.message,
            },
            None => Ended {
                state: match is_partial {
                    true => RunState::Partial,
                    false => RunState::Done,
                },
                code: if is_partial { code::PARTIAL } else { 0 },
                summary: summaries.join(" · "),
            },
        };
        (ended, files)
    }

    fn step(
        &self,
        schedule: &Schedule,
        step: &Step,
        run: i64,
        open: &mut HashMap<Uuid, Connection>,
        log: &mut Log,
    ) -> Result<Report, Broken> {
        let mut connect = |id: Uuid, name: &str, log: &mut Log| match open.get(&id) {
            Some(connection) => Ok(connection.clone()),
            None => {
                log.progress("Connecting");
                let connection = self.open(id, name)?;
                open.insert(id, connection.clone());
                Ok::<_, Broken>(connection)
            }
        };
        let connection = connect(step.connection, &step.connection_name, log)?;
        let mut job = step.job_at(&jiff::ZonedDateTime::now());
        if let Some(other) = job.other() {
            other.give(connect(other.connection, &other.name, log)?);
        }
        // Rows that nobody asked for would end up in the system's journal.
        if let Job::RunSql(job) = &mut job
            && job.target == Target::Stdout
        {
            job.target = Target::File(PathBuf::from(if cfg!(windows) {
                "NUL"
            } else {
                "/dev/null"
            }));
        }
        let known = self.store.schedules().files(schedule.id, step.id);
        let known = known.recv_blocking().map_err(file_error)?;
        let folder = folder_of(&job);
        let had_folder = folder.as_ref().is_some_and(|folder| folder.exists());
        let is_own = allow_replacing_own(&mut job, &known);

        let work = {
            let (step, connection) = (step.clone(), connection.clone());
            Running::start(move |control| {
                if let Job::Generate(job) = &mut job
                    && !job.truncate
                {
                    job.go_on(&connection, control)?;
                }
                Work::read(&step, job, connection.profile(), &connection, control)
            })
        };
        let work = self.wait(&work)?;
        match work.need {
            Some(Need::ReadOnly) => {
                let name = &connection.profile().name;
                let message = format!("“{name}” is a read-only connection.");
                return Err(Broken::new(code::REFUSED, message));
            }
            Some(_) if work.wants_consent(step) => {
                let name = &connection.profile().name;
                let why = match &step.agreed {
                    Some(_) => "this step does something else now than what you agreed to",
                    None => "you didn't agree to this step yet",
                };
                let message = format!(
                    "“{name}” is protected, and {why}. Open the job and save it to look at it."
                );
                return Err(Broken::new(code::REFUSED, message));
            }
            _ => {}
        }
        let report = self.watch(work.job.start(connection), &step.title(), log)?;

        let made = folder.filter(|_| !had_folder || is_own);
        let single = report.files.iter().filter(|path| path.is_file()).cloned();
        let files = written(&single.collect::<Vec<_>>(), made.as_deref());
        if !files.is_empty() {
            let added = self
                .store
                .schedules()
                .add_files(schedule.id, step.id, run, files);
            added.recv_blocking().map_err(file_error)?;
            self.clean_up(schedule.id, step, log).map_err(file_error)?;
        }
        Ok(report)
    }

    /// Deletes the files of old runs of a step, and nothing else.
    fn clean_up(&self, schedule: Uuid, step: &Step, log: &mut Log) -> Result<(), StoreError> {
        let runs = self
            .store
            .schedules()
            .files(schedule, step.id)
            .recv_blocking()?;
        let keep = step.keep.map_or(REMEMBERED, |keep| keep.max(1) as usize);
        let (kept, old) = runs.split_at(keep.min(runs.len()));
        let mut forgotten = Vec::new();
        for (run, files) in old {
            forgotten.push(*run);
            if step.keep.is_none() {
                continue;
            }
            // A newer run may have written to the same place.
            let is_newer = |path: &Path| {
                let mut newer = kept.iter().flat_map(|(_, files)| files);
                newer.any(|file| file.path == path)
            };
            let files: Vec<_> = files
                .iter()
                .filter(|f| !is_newer(&f.path))
                .cloned()
                .collect();
            let there = files.iter().filter(|file| file.path.exists()).count();
            let left = remove(&files);
            for (path, why) in &left {
                log.say(format!("  Not deleted, because {why}: {}", path.display()));
            }
            if there > left.len() {
                let gone = ui::count(there - left.len(), "old file", "old files");
                log.say(format!("  {gone} deleted"));
            }
        }
        let forgotten = self
            .store
            .schedules()
            .forget_files(schedule, step.id, forgotten);
        forgotten.recv_blocking()
    }

    /// Connects without ever asking anybody.
    fn open(&self, id: Uuid, name: &str) -> Result<Connection, Broken> {
        let profiles = self.store.connections().list();
        let profiles = profiles.recv_blocking().map_err(file_error)?;
        let profile = profiles.into_iter().find(|p| p.id == id);
        let profile = profile.ok_or_else(|| {
            Broken::new(code::USAGE, format!("The connection “{name}” was deleted."))
        })?;
        let known = self
            .vault
            .credentials(profile.id, profile.remember, &profile.params);
        let opened = self.core.open(&profile, known.credentials);
        let opened = self.until_stopped(async { opened.recv().await.ok() })?;
        opened.ok_or_else(stopped)?.map_err(|error| {
            if error.kind != ConnectErrorKind::Authentication {
                return Broken::new(code::CONNECTION, error.message);
            }
            // Only now does it matter: some servers want no password.
            let name = &profile.name;
            match known.problem {
                Some(SecretError::Locked) => Broken::new(
                    code::KEYCHAIN,
                    format!(
                        "The keychain is locked, so there is no password for “{name}”. Nobody \
                         was there to unlock it."
                    ),
                ),
                Some(problem) => Broken::new(
                    code::KEYCHAIN,
                    format!("There is no password for “{name}”. {problem}"),
                ),
                None if profile.remember != Remember::Keychain => Broken::new(
                    code::CONNECTION,
                    format!(
                        "{} The password of “{name}” isn't kept in the keychain, so the job \
                         can't use it.",
                        error.message
                    ),
                ),
                None => Broken::new(code::CONNECTION, error.message),
            }
        })
    }

    fn until_stopped<T>(&self, work: impl Future<Output = T>) -> Result<T, Broken> {
        let stop = async {
            // Without a runtime nobody ever says so.
            if self.interrupted.recv().await.is_err() {
                std::future::pending::<()>().await;
            }
            Err(stopped())
        };
        block_on(or(async { Ok(work.await) }, stop))
    }

    fn wait<T>(&self, running: &Running<T>) -> Result<T, Broken> {
        Ok(self.until_stopped(running.result())??)
    }

    /// Follows a job until it ends.
    fn watch(
        &self,
        mut running: Running<Report>,
        title: &str,
        log: &mut Log,
    ) -> Result<Report, Broken> {
        let lines = running.lines().clone();
        loop {
            let progress = match self.until_stopped(running.progress()) {
                Ok(progress) => progress,
                Err(stopped) => {
                    // It takes back what isn't finished.
                    running.cancel();
                    let _ = running.result_blocking();
                    return Err(stopped);
                }
            };
            while let Ok(line) = lines.try_recv() {
                log.say(format!("  {line}"));
            }
            let Some(progress) = progress else { break };
            let mut parts = vec![title.to_owned()];
            if progress.rows > 0 {
                parts.push(ui::count(progress.rows as usize, "row", "rows"));
            }
            if let Some(done) = progress.thousandths {
                parts.push(format!("{} %", done / 10));
            }
            log.progress(&parts.join(" · "));
        }
        Ok(running.result_blocking()?)
    }

    /// Tells whoever wants to know. Without a mail server or a rule, nothing
    /// is ever sent.
    fn mail(
        &self,
        plan: &Plan,
        ended: &Ended,
        started: SystemTime,
        files: &[PathBuf],
        log: &Log,
    ) -> Result<(), String> {
        let has_failed = ended.state == RunState::Failed;
        let Some(rule) = plan
            .mail
            .as_ref()
            .filter(|rule| rule.when.wants(has_failed))
        else {
            return Ok(());
        };
        let settings = self.store.settings().all().recv_blocking();
        let settings = MailSettings::read(&settings.map_err(|error| error.to_string())?);
        let Some(server) = settings.server else {
            return Err("No mail server is set up in the settings.".into());
        };
        let password = match server.user.is_empty() {
            true => None,
            false => {
                let password = self.vault.mail_password(&server.password_target());
                password.map_err(|error| error.to_string())?
            }
        };
        let limit = u64::from(settings.limit_mb) * 1_000_000;
        let (files, notes) = match rule.attach {
            Attach::Files => attachable(files, limit),
            Attach::Nothing => Default::default(),
        };
        let outcome = match ended.state {
            RunState::Failed => "failed",
            RunState::Partial => "done, with something left out",
            _ => "done",
        };
        let mut text = format!(
            "{}\n\nStarted: {}\nDuration: {}\n",
            ended.summary,
            ui::full_moment(started),
            ui::duration(started.elapsed().unwrap_or_default()),
        );
        for note in notes {
            text.push_str(&format!("{note}\n"));
        }
        text.push_str(&format!("\n{}\n", log.text()));
        let mail = Mail {
            to: rule.to.clone(),
            subject: format!("{}: {outcome}", plan.name),
            text,
            files,
        };
        send(&server, password.as_ref(), &mail)
    }
}

fn stopped() -> Broken {
    Broken {
        is_cancelled: true,
        ..Broken::new(code::CANCELLED, "It was stopped.")
    }
}

fn file_error(error: StoreError) -> Broken {
    Broken::new(code::FILE, error.to_string())
}

/// The folder that a job fills, if it isn't a single file that it writes.
fn folder_of(job: &Job) -> Option<PathBuf> {
    match job {
        Job::Export(job) => is_folder(job).map(ToOwned::to_owned),
        Job::Backup(job) => (job.format == otterbase_core::transfer::BackupFormat::Directory)
            .then(|| job.target.clone()),
        _ => None,
    }
}

/// A name without a date comes again. What this very step wrote there may be
/// replaced, unless somebody changed it. Says whether that is so.
fn allow_replacing_own(job: &mut Job, known: &[(i64, Vec<Written>)]) -> bool {
    let is_own = |path: &Path| {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let mut files = known.iter().flat_map(|(_, files)| files);
        files.any(|file| file.path == path && is_unchanged(file))
    };
    let folder = folder_of(job);
    let (target, if_exists) = match job {
        Job::Backup(job) => (job.target.as_path(), &mut job.if_exists),
        Job::Export(job) => match &job.target {
            Target::File(path) => (path.as_path(), &mut job.if_exists),
            Target::Stdout => return false,
        },
        Job::RunSql(job) => match &job.target {
            Target::File(path) => (path.as_path(), &mut job.if_exists),
            Target::Stdout => return false,
        },
        _ => return false,
    };
    let all_own = match folder {
        None => is_own(target),
        Some(folder) => {
            let entries: Vec<_> = fs::read_dir(folder)
                .into_iter()
                .flatten()
                .flatten()
                .collect();
            !entries.is_empty() && entries.iter().all(|entry| is_own(&entry.path()))
        }
    };
    if all_own {
        *if_exists = IfExists::Replace;
    }
    all_own
}
