//! `mysqldump`, `mysql`, and what MariaDB calls them: which one fits, how to
//! call it, and what its messages mean.

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, PipeReader, Read as _, Write as _},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::Ordering,
    thread,
};

use async_channel::{Receiver, unbounded};
use futures_util::{StreamExt as _, stream};
use tokio::{process::Command, sync::watch};

use super::{dialect::MySqlDialect, door::Door, line_ends::LineEnds};
use crate::{
    Connection, Dialect as _, Pending, ServerInfo,
    catalog::ObjectName,
    process::{self, Said},
    transfer::{
        Archive, Backup, BackupFormat, BackupTerms, BackupTools, Compression, Content, Control,
        ErrorKind, IfExists, JobError, Output, Program, Restore, RestoreErrors, is_archive,
        open_input,
    },
};

pub struct MySqlTools;

/// The names at MySQL and at MariaDB, which also has the old ones.
const DUMP: [&str; 2] = ["mysqldump", "mariadb-dump"];
pub(super) const CLIENT: [&str; 2] = ["mysql", "mariadb"];

impl BackupTools for MySqlTools {
    fn terms(&self) -> BackupTerms {
        BackupTerms {
            dump: DUMP[0],
            restore: CLIENT[0],
            formats: &[BackupFormat::Sql],
            schemas: "databases",
            owners: "Who views and routines run as",
            has_privileges: false,
            inserts: "Names of columns with all rows",
            left_out: "Accounts belong to the server, so they aren't in it.",
            takes_back: false,
            runs_scripts: true,
            copies_file: false,
        }
    }

    fn terms_for(&self, server: &ServerInfo) -> BackupTerms {
        let ours = usize::from(is_maria(&server.version));
        BackupTerms {
            dump: DUMP[ours],
            restore: CLIENT[ours],
            ..self.terms()
        }
    }

    fn find(&self, _: u32, folder: Option<&Path>) -> Result<Program, JobError> {
        choose(&DUMP, false, folder)
    }

    fn find_for(&self, server: &ServerInfo, folder: Option<&Path>) -> Result<Program, JobError> {
        choose(&DUMP, is_maria(&server.version), folder)
    }

    fn find_restore(
        &self,
        server: &ServerInfo,
        folder: Option<&Path>,
    ) -> Result<Program, JobError> {
        choose(&CLIENT, is_maria(&server.version), folder)
    }

    fn backup(
        &self,
        job: &Backup,
        connection: &Connection,
        control: &Control,
    ) -> Result<u64, JobError> {
        let program = self.find_for(connection.server(), job.programs.as_deref())?;
        let databases = databases(job, connection, control)?;
        check_generated(job, &program, &databases, connection, control)?;
        let runs = runs(job, &program, &databases)?;
        let place = Place::new(job)?;
        let mut output = place.output(job)?;
        let door = door(&program, connection, control)?;
        control.line(format!("{} {}", name(&program), program.version));
        for run in runs {
            output.write(run.before.as_bytes())?;
            let mut command = command(&program, &door);
            command.args(&run.arguments);
            let (from, to) = io::pipe().map_err(unusable)?;
            let keeps_definers = job.owners;
            let writer = thread::spawn(move || collect(from, output, keeps_definers));
            let ended = start(command, Stdio::null(), to.into(), connection, control, None);
            let written = writer.join().map_err(|_| closed())?;
            let ended = ended?;
            // If it can't be written, the program fails as well, but doesn't
            // know why.
            output = written?;
            if !ended.is_ok {
                return Err(failure(&program, &ended.errors));
            }
        }
        output.finish()?;
        place.publish(job)
    }

    fn contents(&self, file: &Path, _: Option<&Path>, _: &Control) -> Result<Archive, JobError> {
        Err(foreign(file))
    }

    fn restore(
        &self,
        job: &Restore,
        connection: &Connection,
        control: &Control,
    ) -> Result<Vec<String>, JobError> {
        if is_archive(&job.file)? {
            return Err(foreign(&job.file));
        }
        if job.items.is_some() || job.content != Content::All || job.clean {
            return Err(JobError::invalid(
                "A backup made of SQL can only be restored as a whole.",
            ));
        }
        if job.on_error == RestoreErrors::TakeBack {
            return Err(JobError::invalid(
                "New tables can't be taken back here, so restoring can't be all or nothing. \
                 Choose whether to stop after an error or to go on.",
            ));
        }
        let is_maria = is_maria(&connection.server().version);
        let program = choose(&CLIENT, is_maria, job.programs.as_deref())?;
        let input = open_input(&job.file)?;
        let door = door(&program, connection, control)?;
        let mut command = command(&program, &door);
        // Without its own commands, some of which run programs or write files.
        // A backup that somebody else made could hold them.
        command.args(["--binary-mode", "--batch"]);
        if job.on_error == RestoreErrors::Skip {
            command.arg("--force");
        }
        control.line(format!("{} {}", name(&program), program.version));
        let (from, mut to) = io::pipe().map_err(unusable)?;
        let (read, share) = unbounded();
        let (path, size) = (job.file.clone(), input.size);
        let feeder = thread::spawn(move || -> Result<(), JobError> {
            let (mut reader, done) = (input.reader, input.read);
            let mut buffer = vec![0; 256 * 1024];
            loop {
                let count = reader.read(&mut buffer);
                let count = count.map_err(|error| JobError::file(&path, "read", &error))?;
                // It is gone, and will have said why.
                if count == 0 || to.write_all(&buffer[..count]).is_err() {
                    return Ok(());
                }
                let share = done.load(Ordering::Relaxed) * 1000 / size.max(1);
                let _ = read.try_send(u16::try_from(share.min(1000)).unwrap_or(1000));
            }
        });
        let ended = start(
            command,
            from.into(),
            Stdio::piped(),
            connection,
            control,
            Some(share),
        );
        let fed = feeder.join().map_err(|_| closed())?;
        let ended = ended?;
        fed?;
        if ended.is_ok || (job.on_error == RestoreErrors::Skip && !ended.errors.is_empty()) {
            return Ok(ended.errors);
        }
        Err(failure(&program, &ended.errors))
    }
}

pub(super) fn is_maria(version: &str) -> bool {
    version.contains("MariaDB")
}

/// What it is called, for messages.
fn name(program: &Program) -> String {
    let name = program.path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn foreign(file: &Path) -> JobError {
    JobError::invalid(format!(
        "{} is a backup of PostgreSQL, which can't be restored here.",
        file.display()
    ))
}

/// The newest one of the server's own kind. The other kind also works, but
/// doesn't know everything that is special about the server.
pub(super) fn choose(
    names: &[&str],
    is_for_maria: bool,
    folder: Option<&Path>,
) -> Result<Program, JobError> {
    let found = installed(names, folder);
    let version = |program: &Program| {
        let parts = program.version.split(|c: char| !c.is_ascii_digit());
        let parts = parts.map_while(|part| part.parse::<u32>().ok());
        parts.collect::<Vec<_>>()
    };
    let best = found
        .into_iter()
        .max_by_key(|program| (is_maria(&program.version) == is_for_maria, version(program)));
    best.ok_or_else(|| {
        let place = folder.map_or_else(
            || "on this computer".to_owned(),
            |folder| format!("in {}", folder.display()),
        );
        let (name, server) = match is_for_maria {
            true => (names[1], "MariaDB"),
            false => (names[0], "MySQL"),
        };
        JobError::new(
            ErrorKind::Program,
            format!(
                "The program {name} wasn't found {place}. Install the client programs of \
                 {server}, or choose the folder they are in."
            ),
        )
    })
}

fn installed(names: &[&str], folder: Option<&Path>) -> Vec<Program> {
    let folders = match folder {
        Some(folder) => vec![folder.to_owned()],
        None => usual_folders(),
    };
    let mut seen = Vec::new();
    let mut found = Vec::new();
    for path in folders
        .iter()
        .flat_map(|folder| names.iter().map(|name| process::program_in(folder, name)))
    {
        let Ok(real) = fs::canonicalize(&path) else {
            continue;
        };
        if !real.is_file() || seen.contains(&real) {
            continue;
        }
        seen.push(real);
        let Some(text) = process::answer(&path, &["--version"]) else {
            continue;
        };
        if let Some(version) = version(&text) {
            let major = version.split('.').next().and_then(|it| it.parse().ok());
            found.push(Program {
                path,
                major: major.unwrap_or(0),
                version,
            });
        }
    }
    found
}

/// The version of the server that a program belongs to. Some also tell their
/// own.
///
/// `mysqldump  Ver 8.4.3 for Linux on x86_64 (MySQL Community Server - GPL)`
/// `mysqldump  Ver 10.13 Distrib 5.7.44, for Linux (x86_64)`
/// `mariadb-dump from 11.8.2-MariaDB, client 10.20 for linux (x86_64)`
fn version(text: &str) -> Option<String> {
    let after = |word: &str| Some(text.split_once(word)?.1);
    let rest = after(" Distrib ")
        .or_else(|| after(" from "))
        .or_else(|| after(" Ver "))?;
    let end = rest.find([' ', ',', '\n']).unwrap_or(rest.len());
    let version = &rest[..end];
    version
        .starts_with(|c: char| c.is_ascii_digit())
        .then(|| version.to_owned())
}

fn usual_folders() -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut folders: Vec<_> = std::env::split_paths(&path).collect();
    for (parent, start) in [
        ("/opt/homebrew/opt", "mysql"),
        ("/opt/homebrew/opt", "mariadb"),
        ("/usr/local/opt", "mysql"),
        ("/usr/local/opt", "mariadb"),
        ("/usr/local", "mysql"),
        ("/usr/local", "mariadb"),
        ("/opt", "mysql"),
        ("/opt", "mariadb"),
    ] {
        folders.extend(process::versions_in(Path::new(parent), start, "bin"));
    }
    for programs in process::program_files() {
        folders.extend(process::versions_in(
            &programs.join("MySQL"),
            "MySQL Server",
            "bin",
        ));
        folders.extend(process::versions_in(&programs, "MariaDB ", "bin"));
    }
    folders.extend(["/usr/bin", "/usr/local/bin"].map(PathBuf::from));
    folders
}

/// The way to log in that a program knows. Each kind has dropped one that the
/// other still insists on.
pub(super) fn method(program: &Program) -> &'static str {
    match is_maria(&program.version) {
        true => "mysql_native_password",
        false => "caching_sha2_password",
    }
}

fn door(program: &Program, connection: &Connection, control: &Control) -> Result<Door, JobError> {
    let method = method(program);
    let (_, _, handle) = connection.way();
    let connection = connection.clone();
    let door = Pending::spawn(handle, async move { Door::open(&connection, method).await });
    Ok(control.wait(door.recv())?.map_err(|_| closed())??)
}

/// Whether these programs read a variable.
pub(super) fn is_ours(name: &str) -> bool {
    name.starts_with("MYSQL") || name.starts_with("MARIADB")
}

/// Keeps a program from reading logins that the user has saved for it, which
/// it does whatever the arguments say.
pub(super) fn no_logins(door: &Door) -> (String, OsString) {
    ("MYSQL_TEST_LOGIN_FILE".into(), door.nothing().into())
}

/// The arguments that lead a program through the door.
pub(super) fn way(program: &Program, door: &Door) -> Vec<OsString> {
    let mut socket = OsString::from("--socket=");
    socket.push(door.socket());
    let others = [
        // A named pipe, where programs know no other sockets.
        match cfg!(windows) {
            true => "--protocol=pipe",
            false => "--protocol=socket",
        },
        // One in a file of the user's would win over the socket.
        "--host=localhost",
        "--user=otterbase",
        "--default-character-set=utf8mb4",
        "--max-allowed-packet=1G",
        match is_maria(&program.version) {
            true => "--skip-ssl",
            false => "--ssl-mode=DISABLED",
        },
    ];
    let others = others.into_iter().map(OsString::from);
    std::iter::once(socket).chain(others).collect()
}

/// Without settings of the user's, which would lead somewhere else.
fn command(program: &Program, door: &Door) -> Command {
    let mut command = Command::new(&program.path);
    for (name, _) in std::env::vars_os() {
        if is_ours(&name.to_string_lossy()) {
            command.env_remove(name);
        }
    }
    command.envs([no_logins(door)]);
    // This one has to be the first.
    command.arg("--no-defaults").args(way(program, door));
    command
}

/// The databases that a backup is of, if it isn't of some tables.
fn databases(
    job: &Backup,
    connection: &Connection,
    control: &Control,
) -> Result<Vec<String>, JobError> {
    let own = &connection.profile().params.database;
    let mut names = job.schemas.clone();
    if names.is_empty() && !job.tables.is_empty() {
        return Ok(names);
    }
    if names.is_empty() && !own.is_empty() {
        names.push(own.clone());
    }
    if names.is_empty() {
        let sql = "select schema_name from information_schema.schemata where schema_name not in \
                   ('mysql', 'information_schema', 'performance_schema', 'sys') order by 1";
        let found = control.wait(connection.metadata().fetch(sql))??;
        names.extend(found.iter().filter_map(|row| row.string(0)));
    }
    names.retain(|name| !job.exclude_schemas.contains(name));
    match names.is_empty() {
        true => Err(JobError::invalid("There is no database to back up.")),
        false => Ok(names),
    }
}

/// MariaDB's program writes the values of generated columns, which MySQL then
/// refuses to restore. Better to know that now than when it is needed.
fn check_generated(
    job: &Backup,
    program: &Program,
    databases: &[String],
    connection: &Connection,
    control: &Control,
) -> Result<(), JobError> {
    let is_mixed = is_maria(&program.version) && !is_maria(&connection.server().version);
    if !is_mixed || job.content == Content::Definitions {
        return Ok(());
    }
    let quote = |name: &String| MySqlDialect.quote_literal(name);
    let mut names: Vec<_> = databases.iter().map(quote).collect();
    names.extend(job.tables.iter().map(|table| quote(&table.schema)));
    let sql = format!(
        "select table_schema, table_name from information_schema.columns \
         where generation_expression <> '' and table_schema in ({})",
        names.join(", ")
    );
    let found = control.wait(connection.metadata().fetch(&sql))??;
    let found = found
        .iter()
        .filter_map(|row| Some(ObjectName::new(row.string(0)?, row.string(1)?)));
    let is_wanted = |table: &ObjectName| {
        (job.tables.is_empty() || job.tables.contains(table))
            && !job.exclude_tables.contains(table)
            && !job.exclude_rows.contains(table)
    };
    let table = found.into_iter().find(is_wanted);
    table.map_or(Ok(()), |table| {
        Err(JobError::new(
            ErrorKind::Program,
            format!(
                "{table} has a generated column. MySQL couldn't restore what {} of MariaDB \
                 writes for it. Install the client programs of MySQL, or choose the folder they \
                 are in.",
                name(program)
            ),
        ))
    })
}

/// One call of the program.
#[derive(Debug, PartialEq, Eq)]
struct Run {
    /// What is written before what it says.
    before: String,
    arguments: Vec<String>,
}

fn runs(job: &Backup, program: &Program, databases: &[String]) -> Result<Vec<Run>, JobError> {
    let is_maria = is_maria(&program.version);
    let mut arguments: Vec<String> = [
        "--verbose",
        // All from the same moment, without keeping others from writing.
        "--single-transaction",
        "--quick",
        // Bytes that are no text would break the file.
        "--hex-blob",
        // Reading about them needs a privilege that few have.
        "--no-tablespaces",
    ]
    .map(str::to_owned)
    .into();
    if !is_maria {
        // MariaDB lacks the first. The second would tie the backup to the
        // server's replication.
        arguments.extend(["--column-statistics=0", "--set-gtid-purged=OFF"].map(str::to_owned));
    }
    if !job.clean {
        arguments.push("--skip-add-drop-table".into());
    }
    if job.inserts {
        arguments.push("--complete-insert".into());
    }
    let table = |table: &ObjectName| format!("{}.{}", table.schema, table.name);
    for name in &job.exclude_tables {
        arguments.push(format!("--ignore-table={}", table(name)));
    }
    let mut ignored = Vec::new();
    let mut runs = Vec::new();
    let is_whole = job.tables.is_empty();
    let names_databases = is_whole && (databases.len() > 1 || job.create_database);
    if job.content == Content::All && is_maria {
        ignored.extend(
            job.exclude_rows
                .iter()
                .map(|name| format!("--ignore-table-data={}", table(name))),
        );
    } else if job.content != Content::Definitions {
        // MySQL's program only knows how to leave out all of it. So these
        // tables come first, as views may need them.
        for name in &job.exclude_rows {
            ignored.push(format!("--ignore-table={}", table(name)));
            let is_there = match is_whole {
                true => databases.contains(&name.schema),
                false => job.tables.contains(name),
            };
            if job.content == Content::Rows || !is_there {
                continue;
            }
            let mut before = String::new();
            if names_databases {
                let quoted = MySqlDialect.quote_identifier(&name.schema);
                before = format!("CREATE DATABASE IF NOT EXISTS {quoted};\nUSE {quoted};\n");
            }
            let mut arguments = arguments.clone();
            arguments.extend(["--no-data", "--"].map(str::to_owned));
            arguments.extend([name.schema.clone(), name.name.clone()]);
            runs.push(Run { before, arguments });
        }
    }
    arguments.extend(ignored);
    match job.content {
        Content::All => {}
        Content::Definitions => arguments.push("--no-data".into()),
        Content::Rows => {
            arguments.extend(["--no-create-info", "--skip-triggers"].map(str::to_owned));
            if names_databases {
                arguments.push("--no-create-db".into());
            }
        }
    }
    if is_whole && job.content != Content::Rows {
        arguments.extend(["--routines", "--events"].map(str::to_owned));
    }
    if names_databases {
        arguments.push("--databases".into());
    }
    arguments.push("--".into());
    if is_whole {
        arguments.extend_from_slice(databases);
    } else {
        let schema = &job.tables[0].schema;
        if job.tables.iter().any(|table| table.schema != *schema) {
            return Err(JobError::invalid(
                "Tables of several databases don't fit into one backup. Choose those of one \
                 database.",
            ));
        }
        arguments.push(schema.clone());
        let tables = job.tables.iter().filter(|table| {
            // Those without rows have been written.
            is_maria || job.content == Content::Definitions || !job.exclude_rows.contains(table)
        });
        let before = arguments.len();
        arguments.extend(tables.map(|table| table.name.clone()));
        // Without any, it would take all.
        if arguments.len() == before {
            return Ok(runs);
        }
    }
    runs.push(Run {
        before: String::new(),
        arguments,
    });
    Ok(runs)
}

/// Writes what the program says to the file.
fn collect(from: PipeReader, mut output: Output, keeps_definers: bool) -> Result<Output, JobError> {
    let failed = |error: io::Error| {
        JobError::new(
            ErrorKind::Program,
            format!("The program's output can't be read: {error}."),
        )
    };
    let from: Box<dyn io::Read> = match cfg!(windows) {
        true => Box::new(LineEnds::new(from)),
        false => Box::new(from),
    };
    let mut from = BufReader::with_capacity(256 * 1024, from);
    let mut is_start = true;
    loop {
        let chunk = from.fill_buf().map_err(failed)?;
        if chunk.is_empty() {
            return Ok(output);
        }
        if is_start && !keeps_definers && may_have_definer(chunk) {
            let mut line = Vec::new();
            from.read_until(b'\n', &mut line).map_err(failed)?;
            output.write(&without_definer(line))?;
            continue;
        }
        // A line can hold a whole table.
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(chunk.len(), |end| end + 1);
        output.write(&chunk[..count])?;
        is_start = end.is_some();
        from.consume(count);
    }
}

/// Views, triggers, and events have it in a comment for certain versions. If
/// only a part of the line is there yet, better look at all of it.
fn may_have_definer(line: &[u8]) -> bool {
    [&b"/*!50"[..], b"CREATE DEFINER="]
        .iter()
        .any(|start| line.starts_with(start) || start.starts_with(line))
}

/// The account that a view, routine, trigger, or event runs as. Without it,
/// this is whoever restores it.
fn without_definer(line: Vec<u8>) -> Vec<u8> {
    const WORD: &[u8] = b"DEFINER=`";
    let Some(start) = line.windows(WORD.len()).position(|part| part == WORD) else {
        return line;
    };
    let mut at = start + WORD.len() - 1;
    loop {
        // A quoted name, in which a backtick is written twice.
        at += 1;
        while at < line.len() {
            let is_quote = line[at] == b'`';
            at += 1;
            if is_quote {
                match line.get(at) {
                    Some(b'`') => at += 1,
                    _ => break,
                }
            }
        }
        if !line[at..].starts_with(b"@`") {
            break;
        }
        at += 1;
    }
    if line.get(at) == Some(&b' ') {
        at += 1;
    }
    [&line[..start], &line[at..]].concat()
}

struct Ended {
    is_ok: bool,
    /// What went wrong, without the name of the program in front.
    errors: Vec<String>,
}

enum News {
    Said(Said),
    /// How much of a file was read, in thousandths.
    Read(u16),
}

/// Runs a program and passes on what it says.
fn start(
    command: Command,
    input: Stdio,
    output: Stdio,
    connection: &Connection,
    control: &Control,
    share: Option<Receiver<u16>>,
) -> Result<Ended, JobError> {
    let (_, _, handle) = connection.way();
    let (said, lines) = unbounded();
    let (stop, stopped) = watch::channel(false);
    let running = process::run_between(command, input, output, said, stopped);
    let running = Pending::spawn(handle, running);
    let mut errors: Vec<String> = Vec::new();
    let share = share.unwrap_or_else(|| unbounded().1);
    let mut news = Box::pin(stream::select(lines.map(News::Said), share.map(News::Read)));
    let listen = async {
        while let Some(news) = news.next().await {
            let line = match news {
                News::Said(Said::Out(line) | Said::Error(line)) => line,
                News::Read(share) => {
                    control.progress(|progress| progress.thousandths = Some(share));
                    continue;
                }
            };
            match read(&line) {
                Line::Error(error) => errors.push(error),
                Line::Step(step) => control.progress(|progress| progress.step = step),
                Line::Other => {}
            }
            if !line.is_empty() {
                control.line(line);
            }
        }
    };
    let waited = control.wait(listen);
    if let Err(cancelled) = waited {
        // It must be gone before what it was writing is removed.
        stop.send_replace(true);
        let _ = running.recv_blocking();
        return Err(cancelled);
    }
    let status = running.recv_blocking().map_err(|_| closed())?;
    let status = status.map_err(|error| {
        JobError::new(
            ErrorKind::Program,
            format!("The program can't be started: {error}."),
        )
    })?;
    Ok(Ended {
        is_ok: status.success(),
        errors,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Line {
    Error(String),
    Step(String),
    Other,
}

fn read(line: &str) -> Line {
    if let Some(step) = line.strip_prefix("-- ") {
        return Line::Step(step.trim_end_matches('.').to_owned());
    }
    // `ERROR 1050 (42S01) at line 22: Table 'a' already exists`
    if let Some(error) = line.strip_prefix("ERROR ") {
        let known = error.split_once(": ").and_then(|(what, message)| {
            let (_, place) = what.split_once(" at line ")?;
            let number = place.split(' ').next()?;
            let hint = match what.starts_with("1050 ") {
                true => {
                    ". Restore into an empty database, or make a backup that removes what is \
                     there first"
                }
                false => "",
            };
            Some(format!("Line {number}: {message}{hint}"))
        });
        return Line::Error(known.unwrap_or_else(|| error.to_owned()));
    }
    // It calls itself as it was called, with the folder.
    let Some((program, text)) = line.split_once(": ") else {
        return Line::Other;
    };
    let program = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let program = program.strip_suffix(".exe").unwrap_or(program);
    let is_ours = DUMP.contains(&program) || CLIENT.contains(&program);
    if !is_ours || text.starts_with("[Warning]") || text.starts_with("Deprecated") {
        return Line::Other;
    }
    let text = text.strip_prefix("[ERROR] ").unwrap_or(text);
    Line::Error(text.strip_prefix("Got error: ").unwrap_or(text).to_owned())
}

fn failure(program: &Program, errors: &[String]) -> JobError {
    const SHOWN: usize = 6;
    let message = match errors {
        [] => format!("{} ended early without saying why.", name(program)),
        errors => errors[..errors.len().min(SHOWN)].join("\n"),
    };
    JobError::new(ErrorKind::Program, message)
}

fn unusable(error: io::Error) -> JobError {
    JobError::new(
        ErrorKind::Program,
        format!("There is no way to talk to the program: {error}."),
    )
}

fn closed() -> JobError {
    JobError::new(ErrorKind::Connection, "The connection was closed.")
}

/// Where a backup is written until it is complete. Only the user can read it.
struct Place(tempfile::NamedTempFile);

impl Place {
    fn new(job: &Backup) -> Result<Self, JobError> {
        let target = &job.target;
        let failed = |error| JobError::file(target, "written", &error);
        if fs::symlink_metadata(target).is_ok() {
            let problem = match target.is_dir() {
                true => "is a folder.",
                false if job.if_exists == IfExists::Fail => "exists already.",
                false => "",
            };
            if !problem.is_empty() {
                let message = format!("{} {problem}", target.display());
                return Err(JobError::new(ErrorKind::File, message));
            }
        }
        let parent = match target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let mut builder = tempfile::Builder::new();
        builder.prefix(".otterbase-").suffix(".part");
        Ok(Self(builder.tempfile_in(parent).map_err(failed)?))
    }

    fn output(&self, job: &Backup) -> Result<Output, JobError> {
        let failed = |error| JobError::file(&job.target, "written", &error);
        let file: File = self.0.as_file().try_clone().map_err(failed)?;
        let compression = match (Compression::of(&job.target), job.compression) {
            (Compression::None, Some(1..)) => Compression::Gzip,
            (compression, _) => compression,
        };
        Output::to(Box::new(file), job.target.clone(), compression)
    }

    fn publish(self, job: &Backup) -> Result<u64, JobError> {
        let failed = |error| JobError::file(&job.target, "written", &error);
        let file = self.0.as_file();
        file.sync_all().map_err(failed)?;
        let size = file.metadata().map_err(failed)?.len();
        let done = match job.if_exists {
            IfExists::Fail => self.0.persist_noclobber(&job.target),
            IfExists::Replace => self.0.persist(&job.target),
        };
        done.map_err(|error| failed(error.error))?;
        Ok(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(version: &str) -> Program {
        Program {
            path: "/usr/bin/mysqldump".into(),
            version: version.into(),
            major: 8,
        }
    }

    #[test]
    fn reads_versions() {
        for (text, wanted) in [
            (
                "mysqldump  Ver 8.4.3 for Linux on x86_64 (MySQL Community Server - GPL)",
                "8.4.3",
            ),
            (
                "mysqldump  Ver 10.13 Distrib 5.7.44, for Linux (x86_64)",
                "5.7.44",
            ),
            (
                "mysqldump  Ver 10.19 Distrib 10.11.6-MariaDB, for debian-linux-gnu (x86_64)",
                "10.11.6-MariaDB",
            ),
            (
                "mariadb-dump from 11.8.2-MariaDB, client 10.20 for linux (x86_64)",
                "11.8.2-MariaDB",
            ),
        ] {
            assert_eq!(version(text).as_deref(), Some(wanted));
        }
        assert_eq!(version("something else"), None);
    }

    #[test]
    fn says_what_is_missing() {
        let folder = tempfile::tempdir().unwrap();
        let error = MySqlTools.find(8, Some(folder.path())).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Program);
        let start = "The program mysqldump wasn't found in ";
        assert!(error.message.starts_with(start), "{error}");
    }

    // Only there a script can stand in for a program.
    #[cfg(unix)]
    #[test]
    fn takes_the_one_of_the_server() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("mysqldump", "mysqldump  Ver 8.4.3 for Linux"),
            ("mariadb-dump", "mariadb-dump from 11.8.2-MariaDB, client"),
        ] {
            let path = folder.path().join(name);
            fs::write(&path, format!("#!/bin/sh\necho '{text}'\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let find = |is_maria| choose(&DUMP, is_maria, Some(folder.path())).unwrap();
        assert_eq!(find(false).version, "8.4.3");
        assert_eq!(find(true).version, "11.8.2-MariaDB");
        fs::remove_file(folder.path().join("mysqldump")).unwrap();
        assert_eq!(find(false).version, "11.8.2-MariaDB");
    }

    #[test]
    fn tables_without_their_rows() {
        let mut job = Backup::new("a.sql".into());
        job.exclude_rows = vec![ObjectName::new("shop", "--log")];
        let databases = ["shop".to_owned()];
        let of = |job: &Backup, version: &str| runs(job, &program(version), &databases).unwrap();
        let maria = of(&job, "11.8.2-MariaDB");
        assert_eq!(maria.len(), 1);
        let wanted = "--ignore-table-data=shop.--log".to_owned();
        assert!(maria[0].arguments.contains(&wanted));
        let mysql = of(&job, "8.4.3");
        assert_eq!(mysql.len(), 2);
        // Names are never taken for options.
        assert!(
            mysql[0]
                .arguments
                .ends_with(&["--", "shop", "--log"].map(str::to_owned))
        );
        assert!(
            mysql[1]
                .arguments
                .ends_with(&["--", "shop"].map(str::to_owned))
        );
        job.content = Content::Rows;
        assert_eq!(of(&job, "8.4.3").len(), 1);
        job.exclude_rows.clear();
        job.tables = vec![ObjectName::new("a", "x"), ObjectName::new("b", "x")];
        assert!(runs(&job, &program("8.4.3"), &[]).is_err());
    }

    #[test]
    fn leaves_out_accounts() {
        for (line, wanted) in [
            (
                "CREATE DEFINER=`a``b`@`%` PROCEDURE `p`()\n",
                "CREATE PROCEDURE `p`()\n",
            ),
            (
                "/*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */\n",
                "/*!50013 SQL SECURITY DEFINER */\n",
            ),
            (
                "/*!50003 CREATE*/ /*!50017 DEFINER=`r`*/ /*!50003 TRIGGER `t`\n",
                "/*!50003 CREATE*/ /*!50017 */ /*!50003 TRIGGER `t`\n",
            ),
            ("/*!50003 SET x */\n", "/*!50003 SET x */\n"),
            ("CREATE DEFINER=`broken", "CREATE "),
        ] {
            assert!(may_have_definer(line.as_bytes()));
            let found = without_definer(line.as_bytes().to_vec());
            assert_eq!(String::from_utf8(found).unwrap(), wanted);
        }
    }

    #[test]
    fn reads_messages() {
        let error = |text: &str| Line::Error(text.to_owned());
        for (line, wanted) in [
            (
                "ERROR 1050 (42S01) at line 22: Table 'a' already exists",
                error(
                    "Line 22: Table 'a' already exists. Restore into an empty database, or make a \
                     backup that removes what is there first",
                ),
            ),
            (
                "/usr/bin/mysqldump: Got error: 1049: Unknown database 'x' when selecting it",
                error("1049: Unknown database 'x' when selecting it"),
            ),
            (
                "-- Retrieving rows...",
                Line::Step("Retrieving rows".into()),
            ),
            ("mysql: [Warning] Something", Line::Other),
            ("a: b", Line::Other),
        ] {
            assert_eq!(read(line), wanted);
        }
    }
}
