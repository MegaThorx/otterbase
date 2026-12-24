//! `pg_dump` and `pg_restore`: which one fits, how to call it, and what its
//! messages mean.

use std::{
    ffi::OsString,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

use async_channel::unbounded;
use tempfile::TempDir;
use tokio::{process::Command, sync::watch};

use super::{
    proxy::{PORT, Proxy},
    url::{APPLICATION_NAME, OPTIONS},
};
use crate::{
    Connection, Pending,
    catalog::ObjectName,
    process::{self, Said},
    transfer::{
        Archive, ArchiveItem, Backup, BackupFormat, BackupTerms, BackupTools, Content, Control,
        ErrorKind, IfExists, JobError, Program, Restore, RestoreErrors,
    },
};

pub struct PgTools;

const DUMP: &str = "pg_dump";
const RESTORE: &str = "pg_restore";

impl BackupTools for PgTools {
    fn terms(&self) -> BackupTerms {
        BackupTerms {
            dump: DUMP,
            restore: RESTORE,
            formats: &[
                BackupFormat::Custom,
                BackupFormat::Directory,
                BackupFormat::Tar,
                BackupFormat::Sql,
            ],
            schemas: "schemas",
            owners: "Who owns what",
            has_privileges: true,
            inserts: "INSERT statements, for other databases",
            left_out: "Roles belong to the server, so they aren't in it.",
            takes_back: true,
            runs_scripts: false,
        }
    }

    fn find(&self, server_major: u32, folder: Option<&Path>) -> Result<Program, JobError> {
        let found = installed(DUMP, folder);
        choose(&found, server_major).cloned().ok_or_else(|| {
            let what = format!("The server runs PostgreSQL {server_major}");
            missing(DUMP, &what, &found, server_major, folder)
        })
    }

    fn backup(
        &self,
        job: &Backup,
        connection: &Connection,
        control: &Control,
    ) -> Result<u64, JobError> {
        let program = self.find(connection.server().major, job.programs.as_deref())?;
        let place = Place::new(job)?;
        let door = Door::open(connection, control)?;
        let mut command = door.command(&program.path);
        command.args(dump_arguments(job, &program));
        command.arg(option("--file", place.path().as_os_str()));
        control.line(format!("{DUMP} {}", program.version));
        let ended = run(command, connection, control)?;
        if !ended.is_ok {
            return Err(failure(DUMP, &ended.errors));
        }
        place.publish(job)
    }

    fn contents(
        &self,
        file: &Path,
        folder: Option<&Path>,
        control: &Control,
    ) -> Result<Archive, JobError> {
        // The newest one reads them all.
        let found = installed(RESTORE, folder);
        let Some(program) = found.iter().max_by_key(|program| program.major) else {
            return Err(missing(RESTORE, "", &found, 0, folder));
        };
        Ok(parse_list(&list(&program.path, file, control)?))
    }

    fn restore(
        &self,
        job: &Restore,
        connection: &Connection,
        control: &Control,
    ) -> Result<Vec<String>, JobError> {
        let folder = job.programs.as_deref();
        let archive = self.contents(&job.file, folder, control)?;
        let made_by = archive.about.iter().find(|(name, _)| name.contains(DUMP));
        let made_by = made_by.map_or(0, |(_, version)| major(version));
        let found = installed(RESTORE, folder);
        // An older one can't read the file, and a newer one uses settings that
        // the server may not know.
        let wanted = made_by.max(connection.server().major);
        let program = choose(&found, wanted).ok_or_else(|| {
            let what = format!("This backup and its server need version {wanted}");
            missing(RESTORE, &what, &found, wanted, folder)
        })?;
        let door = Door::open(connection, control)?;
        let mut command = door.command(&program.path);
        command.args(restore_arguments(job));
        let database = &connection.profile().params;
        let database = match database.database.is_empty() {
            true => &database.user,
            false => &database.database,
        };
        // As a connection string, because the program would take a name with an
        // equals sign for one.
        let database = database.replace('\\', "\\\\").replace('\'', "\\'");
        command.arg(format!("--dbname=dbname='{database}'"));
        if job.items.is_some() {
            let list = door.folder.path().join("list");
            let mut lines = String::new();
            for item in archive.items.iter().filter(|item| job.wants(item)) {
                // It only looks at the number.
                lines.push_str(&format!("{}; 0 0 -\n", item.id));
            }
            write_private(&list, lines.as_bytes())?;
            command.arg(option("--use-list", list.as_os_str()));
        }
        command.arg("--").arg(absolute(&job.file)?);
        control.line(format!("{RESTORE} {}", program.version));
        let ended = run(command, connection, control)?;
        if ended.is_ok {
            return Ok(Vec::new());
        }
        // It says so if it got to the end nevertheless.
        let went_on = ended
            .errors
            .iter()
            .any(|line| line.contains("errors ignored"));
        match job.on_error == RestoreErrors::Skip && went_on {
            true => Ok(ended.errors),
            false => Err(failure(RESTORE, &ended.errors)),
        }
    }
}

/// Every version of a program that is installed.
fn installed(name: &str, folder: Option<&Path>) -> Vec<Program> {
    let folders = match folder {
        Some(folder) => vec![folder.to_owned()],
        None => usual_folders(),
    };
    let mut found: Vec<Program> = Vec::new();
    for folder in folders {
        let path = folder.join(name);
        if !path.is_file() || found.iter().any(|known| same(&known.path, &path)) {
            continue;
        }
        // Answers at once, without looking for a server.
        let output = std::process::Command::new(&path).arg("--version").output();
        let Some(output) = output.ok().filter(|output| output.status.success()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        // `pg_dump (PostgreSQL) 18.1 (Debian 18.1-1)`
        let version = text.split(") ").nth(1).unwrap_or_default();
        let version = version.split_whitespace().next().unwrap_or_default();
        if major(version) > 0 {
            found.push(Program {
                path,
                version: version.to_owned(),
                major: major(version),
            });
        }
    }
    found
}

fn same(one: &Path, other: &Path) -> bool {
    matches!((fs::canonicalize(one), fs::canonicalize(other)), (Ok(a), Ok(b)) if a == b)
}

fn usual_folders() -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut folders: Vec<_> = std::env::split_paths(&path).collect();
    // Where versions are kept side by side.
    for (parent, start, inner) in [
        ("/usr/lib/postgresql", "", "bin"),
        ("/usr", "pgsql-", "bin"),
        ("/opt", "postgresql", "bin"),
        ("/opt/homebrew/opt", "postgresql@", "bin"),
        ("/opt/homebrew/opt", "libpq", "bin"),
        ("/usr/local/opt", "postgresql@", "bin"),
        ("/usr/local/opt", "libpq", "bin"),
        ("/usr/local", "pgsql", "bin"),
        ("/Applications/Postgres.app/Contents/Versions", "", "bin"),
        ("/Library/PostgreSQL", "", "bin"),
    ] {
        let entries = fs::read_dir(parent).into_iter().flatten().flatten();
        let mut fitting: Vec<_> = entries
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(start))
            .map(|entry| entry.path().join(inner))
            .filter(|folder| folder.is_dir())
            .collect();
        fitting.sort();
        folders.extend(fitting);
    }
    folders.extend(["/usr/bin", "/usr/local/bin"].map(PathBuf::from));
    folders
}

fn major(version: &str) -> u32 {
    let digits = version.split(|c: char| !c.is_ascii_digit()).next();
    digits.and_then(|digits| digits.parse().ok()).unwrap_or(0)
}

/// The oldest that isn't older than what it works with.
fn choose(found: &[Program], wanted: u32) -> Option<&Program> {
    let fitting = found.iter().filter(|program| program.major >= wanted);
    fitting.min_by_key(|program| program.major)
}

fn missing(
    name: &str,
    what: &str,
    found: &[Program],
    wanted: u32,
    folder: Option<&Path>,
) -> JobError {
    let place = folder.map_or_else(
        || "on this computer".to_owned(),
        |folder| format!("in {}", folder.display()),
    );
    let newest = found.iter().max_by_key(|program| program.major);
    let problem = match newest {
        Some(newest) => format!(
            "{what}, but the newest {name} {place} is {}.",
            newest.version
        ),
        None => format!("The program {name} wasn't found {place}."),
    };
    let version = match wanted {
        0 => String::new(),
        wanted => format!(" {wanted}"),
    };
    JobError::new(
        ErrorKind::Program,
        format!(
            "{problem} Install the client programs of PostgreSQL{version} or newer, or choose the \
             folder they are in."
        ),
    )
}

/// The private way to the server, and what a program needs to take it.
struct Door {
    proxy: Proxy,
    folder: TempDir,
    environment: Vec<(&'static str, OsString)>,
}

impl Door {
    fn open(connection: &Connection, control: &Control) -> Result<Self, JobError> {
        let (_, _, handle) = connection.way();
        let proxy = {
            let connection = connection.clone();
            Pending::spawn(handle, async move { Proxy::open(&connection).await })
        };
        let proxy = control.wait(proxy.recv())?.map_err(|_| closed())??;
        let folder = process::private_folder().map_err(unusable)?;
        let params = &connection.profile().params;
        let mut options = params.options.get(OPTIONS).cloned().unwrap_or_default();
        if params.read_only {
            options.push_str(" -c default_transaction_read_only=on");
        }
        let name = params.options.get(APPLICATION_NAME).map(String::as_str);
        let mut environment: Vec<(&str, OsString)> = vec![
            ("PGHOST", proxy.folder().into()),
            ("PGPORT", PORT.to_string().into()),
            ("PGAPPNAME", name.unwrap_or("Otterbase").into()),
            // All of this is done on the other side of the socket.
            ("PGSSLMODE", "disable".into()),
            ("PGGSSENCMODE", "disable".into()),
            ("PGCHANNELBINDING", "disable".into()),
            // Its messages are looked at.
            ("LC_MESSAGES", "C".into()),
        ];
        for (name, value) in [
            ("PGUSER", &params.user),
            ("PGDATABASE", &params.database),
            ("PGOPTIONS", &options.trim_start().to_owned()),
        ] {
            if !value.is_empty() {
                environment.push((name, value.into()));
            }
        }
        if let Some(password) = connection.credentials().password {
            let password = password.reveal();
            if password.contains(['\n', '\r', '\0']) {
                return Err(JobError::invalid(
                    "The PostgreSQL programs can't use a password with a line break.",
                ));
            }
            let password = password.replace('\\', "\\\\").replace(':', "\\:");
            let file = folder.path().join("pass");
            write_private(&file, format!("*:*:*:*:{password}\n").as_bytes())?;
            environment.push(("PGPASSFILE", file.into()));
        }
        Ok(Self {
            proxy,
            folder,
            environment,
        })
    }

    fn command(&self, program: &Path) -> Command {
        debug_assert!(self.proxy.folder().exists());
        let mut command = clean_command(program);
        command.envs(self.environment.iter().map(|(name, value)| (name, value)));
        command.args(["--no-password", "--verbose"]);
        command
    }
}

/// Without settings of the user's that would lead somewhere else.
fn clean_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("PG") {
            command.env_remove(name);
        }
    }
    // It would win over the language of the messages.
    command.env_remove("LC_ALL").env("LC_MESSAGES", "C");
    command
}

fn write_private(path: &Path, content: &[u8]) -> Result<(), JobError> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let written = options
        .open(path)
        .and_then(|mut file| file.write_all(content));
    written.map_err(unusable)
}

fn unusable(error: std::io::Error) -> JobError {
    JobError::new(
        ErrorKind::File,
        format!("A private file for the PostgreSQL programs can't be made: {error}."),
    )
}

fn closed() -> JobError {
    JobError::new(ErrorKind::Connection, "The connection was closed.")
}

/// `--name=value`, so that no value can be taken for an option.
fn option(name: &str, value: &std::ffi::OsStr) -> OsString {
    let mut option = OsString::from(name);
    option.push("=");
    option.push(value);
    option
}

/// A pattern that only means this name.
fn pattern(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn table_pattern(table: &ObjectName) -> String {
    format!("{}.{}", pattern(&table.schema), pattern(&table.name))
}

fn dump_arguments(job: &Backup, program: &Program) -> Vec<String> {
    let format = match job.format {
        BackupFormat::Custom => "custom",
        BackupFormat::Directory => "directory",
        BackupFormat::Tar => "tar",
        BackupFormat::Sql => "plain",
    };
    let mut arguments = vec![format!("--format={format}")];
    let mut add = |name: &str, values: Vec<String>| {
        arguments.extend(values.iter().map(|value| format!("--{name}={value}")));
    };
    let names = |names: &[String]| names.iter().map(|name| pattern(name)).collect();
    let tables = |tables: &[ObjectName]| tables.iter().map(table_pattern).collect();
    add("schema", names(&job.schemas));
    add("exclude-schema", names(&job.exclude_schemas));
    // With their partitions, which hold the rows.
    let and_children = if program.major >= 16 {
        "-and-children"
    } else {
        ""
    };
    let table = if program.major >= 16 {
        "table-and-children"
    } else {
        "table"
    };
    add(table, tables(&job.tables));
    add(
        &format!("exclude-table{and_children}"),
        tables(&job.exclude_tables),
    );
    add(
        &format!("exclude-table-data{and_children}"),
        tables(&job.exclude_rows),
    );
    if let Some(level) = job.compression {
        add("compress", vec![level.min(9).to_string()]);
    }
    if job.jobs > 1 {
        add("jobs", vec![job.jobs.to_string()]);
    }
    for (is_set, name) in [
        (
            !job.schemas.is_empty() || !job.tables.is_empty(),
            "strict-names",
        ),
        (job.content == Content::Definitions, "schema-only"),
        (job.content == Content::Rows, "data-only"),
        (!job.owners, "no-owner"),
        (!job.privileges, "no-privileges"),
        (job.large_objects == Some(true), "blobs"),
        (job.large_objects == Some(false), "no-blobs"),
        (job.inserts, "column-inserts"),
        (job.clean, "clean"),
        (job.clean, "if-exists"),
        (job.create_database, "create"),
    ] {
        if is_set {
            arguments.push(format!("--{name}"));
        }
    }
    arguments
}

fn restore_arguments(job: &Restore) -> Vec<String> {
    let mut arguments = Vec::new();
    for (is_set, name) in [
        (job.content == Content::Definitions, "schema-only"),
        (job.content == Content::Rows, "data-only"),
        (!job.owners, "no-owner"),
        (!job.privileges, "no-privileges"),
        (job.clean, "clean"),
        (job.clean, "if-exists"),
        (
            job.on_error == RestoreErrors::TakeBack,
            "single-transaction",
        ),
        (job.on_error == RestoreErrors::Stop, "exit-on-error"),
        (job.disable_triggers, "disable-triggers"),
    ] {
        if is_set {
            arguments.push(format!("--{name}"));
        }
    }
    if job.jobs > 1 {
        arguments.push(format!("--jobs={}", job.jobs));
    }
    arguments
}

struct Ended {
    is_ok: bool,
    /// What went wrong, without the name of the program in front.
    errors: Vec<String>,
}

/// Runs a program and passes on what it says.
fn run(command: Command, connection: &Connection, control: &Control) -> Result<Ended, JobError> {
    let (_, _, handle) = connection.way();
    let (said, lines) = unbounded();
    let (stop, stopped) = watch::channel(false);
    let running = Pending::spawn(handle, process::run(command, said, stopped));
    let mut errors: Vec<String> = Vec::new();
    let mut in_error = false;
    let listen = async {
        while let Ok(line) = lines.recv().await {
            let (Said::Out(line) | Said::Error(line)) = line;
            let text = line
                .split_once(": ")
                .map_or(&*line, |(program, text)| match program {
                    DUMP | RESTORE => text,
                    _ => &*line,
                });
            if let Some(error) = text.strip_prefix("error: ") {
                errors.push(error.to_owned());
                in_error = true;
            } else if text.starts_with("warning: errors ignored") {
                errors.push(text.replacen("warning: ", "", 1));
            } else if in_error
                && ["detail: ", "hint: ", "DETAIL: ", "HINT: "]
                    .iter()
                    .any(|start| text.starts_with(start))
            {
                errors.push(text.to_owned());
            } else {
                in_error = false;
                let step = text.to_owned();
                control.progress(|progress| progress.step = step);
            }
            control.line(line);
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

fn failure(program: &str, errors: &[String]) -> JobError {
    const SHOWN: usize = 6;
    let message = match errors {
        [] => format!("{program} ended early without saying why."),
        errors => errors[..errors.len().min(SHOWN)].join("\n"),
    };
    JobError::new(ErrorKind::Program, message)
}

/// Where a backup is written until it is complete.
enum Place {
    File(tempfile::TempPath),
    Folder(TempDir),
}

impl Place {
    fn new(job: &Backup) -> Result<Self, JobError> {
        let failed = |error| JobError::file(&job.target, "written", &error);
        let target = &job.target;
        if fs::symlink_metadata(target).is_ok() {
            let is_folder = target.is_dir();
            if job.if_exists == IfExists::Fail {
                return Err(JobError::new(
                    ErrorKind::File,
                    format!("{} exists already.", target.display()),
                ));
            }
            // Never throws away anything but a backup.
            let is_backup = target.join("toc.dat").exists();
            if is_folder && !(job.format == BackupFormat::Directory && is_backup) {
                return Err(JobError::new(
                    ErrorKind::File,
                    format!("{} is a folder and no backup.", target.display()),
                ));
            }
        }
        let parent = match target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let parent = std::path::absolute(parent).map_err(failed)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".otterbase-").suffix(".part");
        Ok(match job.format {
            BackupFormat::Directory => Self::Folder(builder.tempdir_in(parent).map_err(failed)?),
            _ => Self::File(
                builder
                    .tempfile_in(parent)
                    .map_err(failed)?
                    .into_temp_path(),
            ),
        })
    }

    fn path(&self) -> &Path {
        match self {
            Self::File(path) => path,
            Self::Folder(folder) => folder.path(),
        }
    }

    fn publish(self, job: &Backup) -> Result<u64, JobError> {
        let target = &job.target;
        let failed = |error| JobError::file(target, "written", &error);
        match self {
            Self::File(path) => {
                let size = fs::metadata(&path).map_err(failed)?.len();
                let done = match job.if_exists {
                    IfExists::Fail => path.persist_noclobber(target),
                    IfExists::Replace => path.persist(target),
                };
                done.map_err(|error| failed(error.error))?;
                Ok(size)
            }
            Self::Folder(folder) => {
                let mut size = 0;
                for entry in fs::read_dir(folder.path()).map_err(failed)?.flatten() {
                    size += entry.metadata().map_or(0, |entry| entry.len());
                }
                // The old one stays until the new one has its name.
                let mut old = None;
                if target.exists() {
                    let aside = tempfile::Builder::new()
                        .prefix(".otterbase-old-")
                        .tempdir_in(folder.path().parent().unwrap_or(target))
                        .map_err(failed)?;
                    fs::rename(target, aside.path().join("old")).map_err(failed)?;
                    old = Some(aside);
                }
                let path = folder.keep();
                if let Err(error) = fs::rename(&path, target) {
                    if let Some(old) = &old {
                        let _ = fs::rename(old.path().join("old"), target);
                    }
                    let _ = fs::remove_dir_all(path);
                    return Err(failed(error));
                }
                Ok(size)
            }
        }
    }
}

fn absolute(path: &Path) -> Result<PathBuf, JobError> {
    std::path::absolute(path).map_err(|error| JobError::file(path, "read", &error))
}

/// The table of contents as `pg_restore --list` prints it.
fn list(program: &Path, file: &Path, control: &Control) -> Result<String, JobError> {
    control.check()?;
    let mut command = clean_command(program).into_std();
    command.arg("--list").arg("--").arg(absolute(file)?);
    let output = command.output().map_err(|error| {
        JobError::new(
            ErrorKind::Program,
            format!("{RESTORE} can't be started: {error}."),
        )
    })?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let errors = said.lines().filter_map(|line| line.split_once("error: "));
        let errors: Vec<_> = errors.map(|(_, error)| error.to_owned()).collect();
        return Err(failure(RESTORE, &errors));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Kinds of more than one word.
const KINDS: &[&str] = &[
    "ACCESS METHOD",
    "CHECK CONSTRAINT",
    "DATABASE PROPERTIES",
    "DEFAULT ACL",
    "EVENT TRIGGER",
    "FK CONSTRAINT",
    "FOREIGN DATA WRAPPER",
    "FOREIGN SERVER",
    "FOREIGN TABLE",
    "INDEX ATTACH",
    "LARGE OBJECT",
    "MATERIALIZED VIEW DATA",
    "MATERIALIZED VIEW",
    "OPERATOR CLASS",
    "OPERATOR FAMILY",
    "PROCEDURAL LANGUAGE",
    "PUBLICATION TABLES IN SCHEMA",
    "PUBLICATION TABLE",
    "ROW SECURITY",
    "SECURITY LABEL",
    "SEQUENCE OWNED BY",
    "SEQUENCE SET",
    "SHELL TYPE",
    "STATISTICS DATA",
    "SUBSCRIPTION TABLE",
    "TABLE ATTACH",
    "TABLE DATA",
    "TEXT SEARCH CONFIGURATION",
    "TEXT SEARCH DICTIONARY",
    "TEXT SEARCH PARSER",
    "TEXT SEARCH TEMPLATE",
    "USER MAPPING",
];

fn parse_list(text: &str) -> Archive {
    let mut archive = Archive::default();
    for line in text.lines() {
        if let Some(about) = line.strip_prefix(';') {
            if let Some((name, value)) = about.trim().split_once(": ") {
                archive
                    .about
                    .push((name.to_owned(), value.trim().to_owned()));
            }
            continue;
        }
        // `215; 1259 16385 TABLE public users postgres`
        let Some((id, rest)) = line.split_once("; ") else {
            continue;
        };
        let (Ok(id), Some(rest)) = (id.parse(), rest.splitn(3, ' ').nth(2)) else {
            continue;
        };
        let kind = KINDS.iter().find(|kind| {
            rest.strip_prefix(**kind)
                .is_some_and(|rest| rest.starts_with(' '))
        });
        let kind = kind.map_or_else(|| rest.split(' ').next().unwrap_or_default(), |kind| *kind);
        let rest = rest[kind.len()..].trim_start();
        let (schema, rest) = rest.split_once(' ').unwrap_or(("-", rest));
        let (name, owner) = rest.rsplit_once(' ').unwrap_or((rest, ""));
        archive.items.push(ArchiveItem {
            id,
            kind: kind.to_owned(),
            schema: if schema == "-" {
                String::new()
            } else {
                schema.to_owned()
            },
            name: name.to_owned(),
            owner: owner.to_owned(),
        });
    }
    archive
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(folder: &Path, name: &str, version: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let path = folder.join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\necho '{name} (PostgreSQL) {version}'\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn says_what_is_missing() {
        let folder = tempfile::tempdir().unwrap();
        let find = |server| PgTools.find(server, Some(folder.path()));
        let error = find(18).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Program);
        assert!(
            error
                .message
                .starts_with("The program pg_dump wasn't found in ")
        );
        script(folder.path(), DUMP, "16.4 (Debian 16.4-1)");
        assert_eq!(find(15).unwrap().version, "16.4");
        let error = find(18).unwrap_err().message;
        assert!(error.starts_with("The server runs PostgreSQL 18, but the newest pg_dump in "));
        assert!(error.contains("is 16.4. Install the client programs of PostgreSQL 18 or newer"));
    }

    #[test]
    fn takes_the_oldest_that_fits() {
        let program = |major: u32| Program {
            path: PathBuf::new(),
            version: major.to_string(),
            major,
        };
        let found = [18, 15, 16, 14].map(program);
        assert_eq!(choose(&found, 15).unwrap().major, 15);
        assert_eq!(choose(&found, 17).unwrap().major, 18);
        assert!(choose(&found, 19).is_none());
    }

    #[test]
    fn names_are_never_patterns_or_options() {
        let mut job = Backup::new("a".into());
        job.tables = vec![ObjectName::new("a*", "--clean \"x\".y")];
        let program = Program {
            path: PathBuf::new(),
            version: "18.1".into(),
            major: 18,
        };
        let arguments = dump_arguments(&job, &program);
        let wanted = "--table-and-children=\"a*\".\"--clean \"\"x\"\".y\"";
        assert!(arguments.contains(&wanted.to_owned()), "{arguments:?}");
    }

    #[test]
    fn reads_the_list() {
        let text = ";\n; Archive created at 2025-12-24 10:00:00 CET\n;     dbname: a\n\
            ;     Dumped by pg_dump version: 18.1\n;\n; Selected TOC Entries:\n;\n\
            6; 2615 16384 SCHEMA - shop postgres\n\
            215; 1259 16385 TABLE shop odd name postgres\n\
            3400; 0 16385 TABLE DATA shop odd name postgres\n\
            3250; 2606 16389 CONSTRAINT shop users users_pkey postgres\n";
        let archive = parse_list(text);
        assert_eq!(archive.about.len(), 2);
        assert_eq!(archive.items.len(), 4);
        assert_eq!(archive.items[0].schema, "");
        let data = &archive.items[2];
        assert_eq!(
            (data.id, &*data.kind, &*data.name),
            (3400, "TABLE DATA", "odd name")
        );
    }
}
