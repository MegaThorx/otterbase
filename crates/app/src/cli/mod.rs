//! Otterbase without a window, for scripts and for schedules.
//!
//! Nothing here needs a display. What it does is in `otterbase_core`; this
//! only reads arguments, checks what is allowed, and shows how far it is.

mod args;
mod connect;
mod jobs;
mod schedule;

use std::{
    fmt::Display,
    io::{IsTerminal as _, Read as _, Write as _},
    path::Path,
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};

use clap::Parser as _;
use futures_lite::future::{block_on, or};
use otterbase_core::{
    Connection, ConnectionProfile, Core, Credentials, Driver, Environment,
    compare::Other,
    dialect::Risk,
    driver,
    transfer::{Archive, Control, ErrorKind, Job, JobError, Report, Running, Sql, open_input},
};

use crate::schedule::{Need, code};
use args::{Cli, Command, CompareArgs, ConnectionArgs, CopyArgs, RestoreArgs, SyncArgs, When};

/// Why it ended early, and with which code.
#[derive(Debug)]
pub struct Failure {
    code: u8,
    message: String,
    /// Nobody reads any more what this writes, so there is nobody to tell.
    is_quiet: bool,
}

impl Failure {
    fn new(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            is_quiet: false,
        }
    }

    fn database(message: impl Into<String>) -> Self {
        Self::new(code::DATABASE, message)
    }

    fn usage(message: impl Into<String>) -> Self {
        Self::new(code::USAGE, message)
    }

    fn connection(message: impl Into<String>) -> Self {
        Self::new(code::CONNECTION, message)
    }

    fn refused(message: impl Into<String>) -> Self {
        Self::new(code::REFUSED, message)
    }

    fn file(message: impl Into<String>) -> Self {
        Self::new(code::FILE, message)
    }

    fn cancelled() -> Self {
        Self::new(code::CANCELLED, "Cancelled.")
    }
}

impl From<JobError> for Failure {
    fn from(error: JobError) -> Self {
        Self {
            is_quiet: error.kind == ErrorKind::Closed,
            ..Self::new(code::of(error.kind), error.message)
        }
    }
}

/// Runs what the arguments ask for. `None` if they ask for the window.
pub fn run() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|first| first == "--bench") || !to_open().is_empty() {
        return None;
    }
    // Ends the program itself if the arguments are wrong, with code 2.
    let cli = Arc::new(Cli::parse());
    Some(match execute(&cli) {
        Ok(code) => ExitCode::from(code),
        Err(failure) => {
            if !failure.is_quiet {
                tell(&failure.message);
            }
            ExitCode::from(failure.code)
        }
    })
}

/// Files and URLs of databases that the window should open, if the arguments
/// are nothing else.
pub fn to_open() -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    let args = std::env::args_os().skip(1);
    let texts = args.map(|arg| {
        let text = arg.into_string().ok()?;
        let path = Path::new(&text);
        if driver::by_file(path).is_some() {
            // Without a folder it wouldn't look like a path.
            return std::path::absolute(path)
                .ok()?
                .into_os_string()
                .into_string()
                .ok();
        }
        driver::by_url(&text).is_some().then_some(text)
    });
    texts.collect::<Option<_>>().unwrap_or_default()
}

fn execute(cli: &Arc<Cli>) -> Result<u8, Failure> {
    let connection = match &cli.command {
        Command::Connections { json } => return list_connections(*json),
        Command::Restore(args) if args.list => return list_contents(args),
        Command::Schedule { command } => return schedule::execute(command, cli.quiet),
        Command::Run(args) => &args.connection,
        Command::Export(args) => &args.connection,
        Command::Import(args) => &args.connection,
        Command::Backup(args) => &args.connection,
        Command::Restore(args) => &args.connection,
        Command::Generate(args) => &args.connection,
        Command::Compare(args) => &args.connection,
        Command::Sync(args) => &args.connection,
        Command::Copy(args) => &args.connection,
        Command::Snapshot(args) => &args.connection,
        Command::Job { connection, .. } => connection,
    };
    // Mistakes in the arguments show before anyone is asked for a password.
    let mut ready = match &cli.command {
        Command::Run(args) => Some(jobs::run(args)?),
        Command::Export(args) => Some(jobs::export(args)?),
        Command::Backup(args) => Some(jobs::backup(args)?),
        Command::Snapshot(args) => Some(jobs::snapshot(args)?),
        Command::Job { file, .. } => {
            let mut text = String::new();
            let read = open_input(file)?.reader.read_to_string(&mut text);
            read.map_err(|error| {
                Failure::file(format!("{} can't be read: {error}", file.display()))
            })?;
            let job = serde_json::from_str(&text).map_err(|error| {
                Failure::usage(format!("{} isn't a job: {error}", file.display()))
            })?;
            Some(job)
        }
        _ => None,
    };
    let has_format = !matches!(&cli.command, Command::Backup(args) if args.format.is_none());
    if let (Some(job), Some(path)) = (&mut ready, &connection.save_job) {
        // It can be saved without a connection, too.
        let params = connect::params(connection)?;
        jobs::settle(job, has_format, params.as_ref())?;
        return save(job, path);
    }
    let from = from(&cli.command, ready.as_mut())?;
    let core = Core::new()
        .map_err(|error| Failure::connection(format!("The network can't be used: {error}")))?;
    let interrupted = core.interrupted();
    let result = (|| {
        let (profile, credentials) = connect::choose(connection)?;
        if let Some(job) = &mut ready {
            jobs::settle(job, has_format, Some(&profile.params))?;
        }
        let opened = connect::open(&core, &profile, credentials)?;
        let from = match from {
            Some((profile, credentials)) => {
                if connection.save_job.is_some() && !is_saved(&cli.command) {
                    return Err(Failure::usage(
                        "A saved job needs a saved connection. Name it with --from.",
                    ));
                }
                let mut other = Other::new(profile.id, profile.name.clone());
                let from = connect::open(&core, &profile, credentials)?;
                other.give(from.clone());
                Some((other, from))
            }
            None => None,
        };
        let interrupted = || async {
            let _ = interrupted.recv().await;
        };
        let mut job = match ready {
            Some(job) => job,
            None => {
                let (cli, opened) = (cli.clone(), opened.clone());
                let from = from.clone();
                let prepared = Running::start(move |control| {
                    Ok(prepare(&cli.command, &opened, from, control))
                });
                let Some(job) = wait(prepared, interrupted())?? else {
                    return Ok(0);
                };
                job
            }
        };
        if let Some(path) = &connection.save_job {
            return save(&job, path);
        }
        if let (Some(other), Some((_, from))) = (job.other(), from) {
            other.give(from);
        }
        if let Job::RunSql(run) = &mut job {
            // What is checked is what runs, even if the file changes.
            run.sql = Sql::Text(run.sql.read()?);
        }
        if let Some(problem) = job.problem(&opened) {
            return Err(Failure::usage(problem));
        }
        {
            let (job, opened) = (job.clone(), opened.clone());
            let risk = Running::start(move |control| job.risk(&opened, control));
            check(&profile, connection, wait(risk, interrupted())?)?;
        }
        let report = watch(cli, job.start(opened), interrupted())?;
        if !cli.quiet {
            for note in &report.notes {
                tell(&note);
            }
            tell(format_args!("{}.", report.summary));
        }
        Ok(if report.is_partial { code::PARTIAL } else { 0 })
    })();
    core.shut_down();
    result
}

/// The connection that is only read from, if the job needs one.
fn from(
    command: &Command,
    ready: Option<&mut Job>,
) -> Result<Option<(ConnectionProfile, Credentials)>, Failure> {
    match command {
        Command::Compare(args) if args.snapshot.is_some() || args.script.is_some() => Ok(None),
        Command::Compare(CompareArgs { from, .. })
        | Command::Sync(SyncArgs { from, .. })
        | Command::Copy(CopyArgs { from, .. }) => connect::choose_from(from),
        _ => match ready.and_then(Job::other) {
            Some(other) => connect::choose_id(other.connection).map(Some),
            None => Ok(None),
        },
    }
}

/// Whether the connection to read from has a name to find it by later.
fn is_saved(command: &Command) -> bool {
    match command {
        Command::Compare(CompareArgs { from, .. })
        | Command::Sync(SyncArgs { from, .. })
        | Command::Copy(CopyArgs { from, .. }) => from.from.is_some(),
        _ => true,
    }
}

/// The jobs that need a look at the database first. `None` if that was all.
fn prepare(
    command: &Command,
    connection: &Connection,
    from: Option<(Other, Connection)>,
    control: &Control,
) -> Result<Option<Job>, Failure> {
    Ok(Some(match command {
        Command::Compare(args) => jobs::compare(args, from.map(|(other, _)| other))?,
        Command::Sync(args) => jobs::sync(args, connection, from)?,
        Command::Copy(args) => {
            let job = jobs::copy(args, connection, from)?;
            if let Job::Copy(copy) = &job
                && args.dry_run
            {
                let plan = copy.plan(connection, control)?;
                for table in &plan.tables {
                    for note in &table.notes {
                        tell(format_args!("{}: {note}", table.to));
                    }
                }
                let sql = plan.statements(connection.dialect()).join(";\n");
                print(&format!("{sql};\n"))?;
                return Ok(None);
            }
            job
        }
        Command::Import(args) => jobs::import(args, connection, control)?,
        Command::Restore(args) => jobs::restore(args, connection, control)?,
        Command::Generate(args) => {
            let job = jobs::generate(args, connection, control)?;
            if args.preview {
                let (names, rows) = job.preview(connection, args.rows, control)?;
                print_rows(&names, &rows)?;
                return Ok(None);
            }
            Job::Generate(job)
        }
        _ => return Ok(None),
    }))
}

fn print_rows(names: &[String], rows: &[Vec<Option<String>>]) -> Result<(), Failure> {
    let options = otterbase_core::transfer::CsvOptions::default();
    let mut out = String::new();
    let header: Vec<_> = names.iter().map(|name| Some(name.as_str())).collect();
    options.row(&mut out, &header);
    for row in rows {
        let cells: Vec<_> = row.iter().map(Option::as_deref).collect();
        options.row(&mut out, &cells);
    }
    print(&out)
}

/// To standard output, where nobody may listen any more.
fn print(text: &str) -> Result<(), Failure> {
    let mut out = std::io::stdout().lock();
    let written = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    written.map_err(|error| Failure {
        is_quiet: error.kind() == std::io::ErrorKind::BrokenPipe,
        ..Failure::file(format!("Standard output can't be written: {error}"))
    })
}

/// A line for whoever watches. Unlike `eprintln!`, it doesn't mind if nobody
/// does any more, as after `2>&1 | head`.
pub fn tell(line: impl Display) {
    tell_part(format_args!("{line}\n"));
}

fn tell_part(text: impl Display) {
    _ = write!(std::io::stderr().lock(), "{text}");
}

fn save(job: &Job, path: &std::path::Path) -> Result<u8, Failure> {
    let mut text =
        serde_json::to_string_pretty(job).map_err(|error| Failure::usage(error.to_string()))?;
    text.push('\n');
    if path == std::path::Path::new("-") {
        return print(&text).map(|()| 0);
    }
    if driver::by_file(path).is_some() {
        return Err(Failure::file(format!("{} is a database.", path.display())));
    }
    let written = std::fs::write(path, text);
    written
        .map_err(|error| Failure::file(format!("{} can't be written: {error}", path.display())))?;
    Ok(0)
}

/// The same rules as in the window, with a flag in place of a dialog.
fn check(profile: &ConnectionProfile, args: &ConnectionArgs, risk: Risk) -> Result<(), Failure> {
    let name = &profile.name;
    let refused = |message| Err(Failure::refused(message));
    match Need::of(profile, risk) {
        Some(Need::ReadOnly) => refused(format!("“{name}” is a read-only connection.")),
        Some(Need::Destroys(place, what)) if !args.allow_destructive => refused(format!(
            "“{name}” is a {place} connection. {what} Use --allow-destructive if you mean it."
        )),
        Some(_) if profile.environment == Environment::Production && !args.allow_production => {
            refused(format!(
                "“{name}” is a production connection. Use --allow-production to change something."
            ))
        }
        _ => Ok(()),
    }
}

fn wait<T: Send + 'static>(
    running: Running<T>,
    interrupted: impl Future<Output = ()>,
) -> Result<T, Failure> {
    let cancel = async {
        interrupted.await;
        running.cancel();
        running.result().await
    };
    Ok(block_on(or(running.result(), cancel))?)
}

/// Shows how far a job is until it ends.
fn watch(
    cli: &Cli,
    mut running: Running<Report>,
    interrupted: impl Future<Output = ()>,
) -> Result<Report, Failure> {
    let in_terminal = std::io::stderr().is_terminal();
    let shows = !cli.quiet
        && match cli.progress {
            When::Auto => in_terminal,
            When::Always => true,
            When::Never => false,
        };
    let lines = running.lines().clone();
    let every = Duration::from_millis(if in_terminal { 100 } else { 1000 });
    let mut shown = Instant::now();
    let mut is_open = false;
    let clear = |is_open: &mut bool| {
        if std::mem::take(is_open) {
            // Back to the start of the line, and nothing after it.
            tell_part(format_args!("\r\x1b[2K"));
        }
    };
    let mut cancelled = std::pin::pin!(interrupted);
    let mut is_cancelled = false;
    loop {
        enum News {
            Progress(Option<otterbase_core::transfer::Progress>),
            Line(String),
            Interrupted,
        }
        let news = {
            let progress = async { News::Progress(running.progress().await) };
            let line = async {
                match lines.recv().await {
                    Ok(line) => News::Line(line),
                    Err(_) => std::future::pending().await,
                }
            };
            let stop = async {
                if is_cancelled {
                    std::future::pending::<()>().await;
                }
                cancelled.as_mut().await;
                News::Interrupted
            };
            block_on(or(stop, or(line, progress)))
        };
        match news {
            News::Interrupted => {
                is_cancelled = true;
                running.cancel();
            }
            News::Line(line) if shows => {
                clear(&mut is_open);
                tell(&line);
            }
            News::Line(_) => {}
            News::Progress(None) => break,
            News::Progress(Some(progress)) => {
                if !shows || shown.elapsed() < every {
                    continue;
                }
                shown = Instant::now();
                let share = progress.thousandths.map(|done| format!(" {} %", done / 10));
                let rows = match progress.rows {
                    0 => String::new(),
                    rows => format!(" {rows} rows"),
                };
                let text = format!("{}{rows}{}", progress.step, share.unwrap_or_default());
                clear(&mut is_open);
                match in_terminal {
                    true => {
                        let short: String = text.chars().take(78).collect();
                        tell_part(&short);
                        is_open = true;
                    }
                    false => tell(&text),
                }
            }
        }
    }
    clear(&mut is_open);
    while let Ok(line) = lines.try_recv() {
        if shows {
            tell(&line);
        }
    }
    Ok(running.result_blocking()?)
}

fn list_connections(json: bool) -> Result<u8, Failure> {
    let profiles = connect::saved()?;
    let mut out = String::new();
    let environment = |profile: &ConnectionProfile| match profile.environment {
        Environment::Unspecified => "",
        Environment::Development => "development",
        Environment::Test => "test",
        Environment::Staging => "staging",
        Environment::Production => "production",
    };
    if json {
        let list: Vec<_> = profiles
            .iter()
            .map(|profile| {
                serde_json::json!({
                    "id": profile.id,
                    "name": profile.name,
                    "driver": profile.params.driver,
                    "host": profile.params.host,
                    "port": profile.params.port,
                    "user": profile.params.user,
                    "database": profile.params.database,
                    "environment": environment(profile),
                    "read_only": profile.params.read_only,
                })
            })
            .collect();
        out = serde_json::to_string_pretty(&list).unwrap_or_default();
        out.push('\n');
    } else {
        let width =
            |text: fn(&ConnectionProfile) -> usize| profiles.iter().map(text).max().unwrap_or(0);
        let name = width(|profile| profile.name.chars().count());
        let label = width(|profile| profile.params.label().chars().count());
        for profile in &profiles {
            let mut marks = vec![environment(profile)];
            if profile.params.read_only {
                marks.push("read-only");
            }
            marks.retain(|mark| !mark.is_empty());
            let line = format!(
                "{:name$}  {:label$}  {}  {}",
                profile.name,
                profile.params.label(),
                profile.id,
                marks.join(", ")
            );
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    print(&out)?;
    Ok(0)
}

fn contents(
    driver: &dyn Driver,
    args: &RestoreArgs,
    control: &Control,
) -> Result<Archive, Failure> {
    let tools = driver
        .backup_tools()
        .ok_or_else(|| Failure::usage("Backups aren't supported here."))?;
    Ok(tools.contents(&args.file, args.parts.programs.as_deref(), control)?)
}

/// Needs no connection.
fn list_contents(args: &RestoreArgs) -> Result<u8, Failure> {
    let (file, folder) = (args.file.clone(), args.parts.programs.clone());
    if !otterbase_core::transfer::is_archive(&file)? {
        return Err(Failure::usage(
            "This is a file with SQL. Read it to see what is in it.",
        ));
    }
    let start = driver::read_start(&file).unwrap_or_default();
    // A copy of a database is for the driver that knows it.
    let mut drivers = driver::ALL.iter();
    let own = drivers.find(|driver| driver.starts_file(&start));
    let tools = own
        .or(driver::ALL.first())
        .and_then(|driver| driver.backup_tools());
    let tools = tools.ok_or_else(|| Failure::usage("Backups aren't supported here."))?;
    let archive = Running::start(move |control| tools.contents(&file, folder.as_deref(), control));
    let archive = archive.result_blocking()?;
    let mut out = String::new();
    for item in &archive.items {
        let name = match item.schema.is_empty() {
            true => item.name.clone(),
            false => format!("{}.{}", item.schema, item.name),
        };
        out.push_str(&format!("{:>6}  {:<20}  {name}\n", item.id, item.kind));
    }
    print(&out)?;
    Ok(0)
}
