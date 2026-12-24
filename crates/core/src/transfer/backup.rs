//! Backups with the database's own programs.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Control, IfExists, JobError, Running};
use crate::{Connection, Dialect, ServerInfo, catalog::ObjectName};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backup {
    #[serde(default)]
    pub format: BackupFormat,
    /// A folder for [`BackupFormat::Directory`].
    pub target: PathBuf,
    #[serde(default)]
    pub if_exists: IfExists,
    /// Empty for all. Not together with `tables`.
    #[serde(default)]
    pub schemas: Vec<String>,
    #[serde(default)]
    pub exclude_schemas: Vec<String>,
    /// Only these, without what they need.
    #[serde(default)]
    pub tables: Vec<ObjectName>,
    #[serde(default)]
    pub exclude_tables: Vec<ObjectName>,
    /// Tables that are backed up without their rows.
    #[serde(default)]
    pub exclude_rows: Vec<ObjectName>,
    #[serde(default)]
    pub content: Content,
    #[serde(default = "yes")]
    pub owners: bool,
    #[serde(default = "yes")]
    pub privileges: bool,
    /// Files that the database keeps itself. `None` leaves it to the program,
    /// which only takes them along with a whole database.
    #[serde(default)]
    pub large_objects: Option<bool>,
    /// `INSERT` statements, which are slow but work in other databases.
    #[serde(default)]
    pub inserts: bool,
    /// For SQL: removes what is there before creating it again.
    #[serde(default)]
    pub clean: bool,
    /// For SQL: also creates the database.
    #[serde(default)]
    pub create_database: bool,
    /// From 0 for none to 9.
    #[serde(default)]
    pub compression: Option<u8>,
    /// Tables written at the same time, for folders only.
    #[serde(default = "one")]
    pub jobs: u32,
    /// Where the programs are, if not in one of the usual places.
    #[serde(default)]
    pub programs: Option<PathBuf>,
}

fn yes() -> bool {
    true
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupFormat {
    /// One compressed file from which parts can be restored.
    #[default]
    Custom,
    /// The same as a folder with a file for each table.
    Directory,
    Tar,
    /// Statements to read and change.
    Sql,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    #[default]
    All,
    /// Everything but rows.
    Definitions,
    Rows,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restore {
    /// Any backup, also one with statements.
    pub file: PathBuf,
    /// [`ArchiveItem::id`] of what to restore. `None` for everything.
    #[serde(default)]
    pub items: Option<Vec<i32>>,
    #[serde(default)]
    pub content: Content,
    /// Removes what is there before creating it again.
    #[serde(default)]
    pub clean: bool,
    #[serde(default = "yes")]
    pub owners: bool,
    #[serde(default = "yes")]
    pub privileges: bool,
    #[serde(default)]
    pub on_error: RestoreErrors,
    /// Keeps triggers from running while rows are added. Superusers only.
    #[serde(default)]
    pub disable_triggers: bool,
    #[serde(default = "one")]
    pub jobs: u32,
    #[serde(default)]
    pub programs: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreErrors {
    /// Everything or nothing.
    #[default]
    TakeBack,
    Stop,
    /// Goes on with the rest.
    Skip,
}

impl Restore {
    pub fn new(file: PathBuf) -> Self {
        Self {
            file,
            items: None,
            content: Content::All,
            clean: false,
            owners: true,
            privileges: true,
            on_error: RestoreErrors::TakeBack,
            disable_triggers: false,
            jobs: 1,
            programs: None,
        }
    }

    pub fn problem(&self) -> Option<String> {
        if self.file.as_os_str().is_empty() {
            return Some("Choose a file.".into());
        }
        if self.items.as_ref().is_some_and(Vec::is_empty) {
            return Some("Choose at least one object.".into());
        }
        (self.jobs > 1 && self.on_error == RestoreErrors::TakeBack).then(|| {
            "Several jobs can't share one transaction. Choose what happens after an error.".into()
        })
    }

    /// What changes, for asking whether it may run. The names come from the
    /// file, so they are quoted.
    pub fn statements(&self, archive: &Archive, dialect: &dyn Dialect) -> Vec<String> {
        if let Some(statement) = &archive.restored_by {
            return vec![statement.clone()];
        }
        let items = archive.items.iter().filter(|item| self.wants(item));
        let mut statements = Vec::new();
        for item in items {
            let name = dialect.qualified_name(&item.schema, &item.name);
            match item.kind.as_str() {
                "TABLE DATA" if self.content != Content::Definitions => {
                    statements.push(format!("insert into {name} values (…)"));
                }
                "TABLE" | "SCHEMA" | "VIEW" | "SEQUENCE" if self.content != Content::Rows => {
                    let kind = item.kind.to_lowercase();
                    let name = match item.kind.as_str() {
                        "SCHEMA" => dialect.quote_identifier(&item.name),
                        _ => name,
                    };
                    if self.clean {
                        statements.push(format!("drop {kind} {name}"));
                    }
                    statements.push(format!("create {kind} {name}"));
                }
                _ => {}
            }
        }
        if statements.is_empty() {
            statements.push(match self.clean {
                true => "drop schema restored".into(),
                false => "create schema restored".into(),
            });
        }
        statements
    }

    pub(crate) fn wants(&self, item: &ArchiveItem) -> bool {
        self.items.as_ref().is_none_or(|ids| ids.contains(&item.id))
    }

    pub fn start(self, connection: Connection) -> Running<Vec<String>> {
        Running::start(move |control| self.run(&connection, control))
    }

    /// Returns what didn't work, if errors are skipped.
    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Vec<String>, JobError> {
        if let Some(problem) = self.problem() {
            return Err(JobError::invalid(problem));
        }
        if connection.profile().params.read_only {
            // The programs don't go through a session that would refuse it.
            return Err(JobError::new(
                super::ErrorKind::Refused,
                "This connection is read-only, so nothing can be restored.",
            ));
        }
        let is_archive = is_archive(&self.file)?;
        let tools = connection.driver().backup_tools();
        if let Some(tools) = tools.filter(|tools| is_archive || tools.terms().runs_scripts) {
            return tools.restore(self, connection, control);
        }
        match is_archive {
            true => Err(unsupported(connection)),
            false => super::plain::restore(self, connection, control),
        }
    }
}

impl Backup {
    pub fn new(target: PathBuf) -> Self {
        Self {
            format: BackupFormat::Custom,
            target,
            if_exists: IfExists::Fail,
            schemas: Vec::new(),
            exclude_schemas: Vec::new(),
            tables: Vec::new(),
            exclude_tables: Vec::new(),
            exclude_rows: Vec::new(),
            content: Content::All,
            owners: true,
            privileges: true,
            large_objects: None,
            inserts: false,
            clean: false,
            create_database: false,
            compression: None,
            jobs: 1,
            programs: None,
        }
    }

    pub fn problem(&self) -> Option<String> {
        let is_sql = self.format == BackupFormat::Sql;
        let problem = if self.target.as_os_str().is_empty() {
            "Choose a file."
        } else if !self.schemas.is_empty() && !self.tables.is_empty() {
            "Choose either schemas or tables."
        } else if self.jobs > 1 && self.format != BackupFormat::Directory {
            "Only a folder can be written by several jobs."
        } else if self.compression.is_some_and(|level| level > 0)
            && self.format == BackupFormat::Tar
        {
            "Tar files can't be compressed. Choose another format."
        } else if (self.clean || self.create_database) && !is_sql {
            "Whether objects are removed first is decided when restoring this format."
        } else if self.clean && self.content == Content::Rows {
            "Without definitions nothing can be removed first."
        } else {
            return None;
        };
        Some(problem.into())
    }

    pub fn start(self, connection: Connection) -> Running<u64> {
        Running::start(move |control| self.run(&connection, control))
    }

    /// Returns the size in bytes.
    pub fn run(&self, connection: &Connection, control: &Control) -> Result<u64, JobError> {
        if let Some(problem) = self.problem() {
            return Err(JobError::invalid(problem));
        }
        let tools = tools(connection)?;
        if !tools.terms().formats.contains(&self.format) {
            return Err(JobError::invalid(format!(
                "{} only writes SQL scripts. Choose that format.",
                tools.terms().dump
            )));
        }
        tools.backup(self, connection, control)
    }
}

/// A program that was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    /// Such as `18.1`.
    pub version: String,
    pub major: u32,
}

/// What is in a backup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Archive {
    /// When, from which database, and with which version it was made.
    pub about: Vec<(String, String)>,
    pub items: Vec<ArchiveItem>,
    /// The one statement that restores it, if there is one. It replaces the
    /// whole database.
    pub restored_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveItem {
    pub id: i32,
    /// As the archive calls it, such as `TABLE DATA`.
    pub kind: String,
    /// Empty if it is in none.
    pub schema: String,
    pub name: String,
    pub owner: String,
}

/// What the backups of a database have, in its own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupTerms {
    /// The program that writes backups, and the one that restores them.
    pub dump: &'static str,
    pub restore: &'static str,
    /// The usual one first.
    pub formats: &'static [BackupFormat],
    /// What schemas are called.
    pub schemas: &'static str,
    /// What [`Backup::owners`] keeps.
    pub owners: &'static str,
    /// Whether backups say who may do what.
    pub has_privileges: bool,
    /// What [`Backup::inserts`] does.
    pub inserts: &'static str,
    /// What is never in a backup.
    pub left_out: &'static str,
    /// Whether restoring can be all or nothing.
    pub takes_back: bool,
    /// Whether scripts are for the program as well. If not, Otterbase runs
    /// them itself.
    pub runs_scripts: bool,
    /// Whether Otterbase does it all by itself, and [`BackupFormat::Custom`]
    /// is a copy of the database, always whole and restored as a whole.
    pub copies_file: bool,
}

/// The programs of one kind of database.
pub trait BackupTools: Send + Sync {
    fn terms(&self) -> BackupTerms;

    /// The same for one server, as relatives have names of their own.
    fn terms_for(&self, server: &ServerInfo) -> BackupTerms {
        let _ = server;
        self.terms()
    }

    /// The program that would back up such a server, or what is missing.
    fn find(&self, server_major: u32, folder: Option<&Path>) -> Result<Program, JobError>;

    /// The same for databases where the version isn't all that counts.
    fn find_for(&self, server: &ServerInfo, folder: Option<&Path>) -> Result<Program, JobError> {
        self.find(server.major, folder)
    }

    /// The program that would restore a backup there.
    fn find_restore(
        &self,
        server: &ServerInfo,
        folder: Option<&Path>,
    ) -> Result<Program, JobError> {
        self.find_for(server, folder)
    }

    fn backup(
        &self,
        job: &Backup,
        connection: &Connection,
        control: &Control,
    ) -> Result<u64, JobError>;

    fn contents(
        &self,
        file: &Path,
        folder: Option<&Path>,
        control: &Control,
    ) -> Result<Archive, JobError>;

    fn restore(
        &self,
        job: &Restore,
        connection: &Connection,
        control: &Control,
    ) -> Result<Vec<String>, JobError>;
}

pub(crate) fn tools(connection: &Connection) -> Result<&'static dyn BackupTools, JobError> {
    let tools = connection.driver().backup_tools();
    tools.ok_or_else(|| unsupported(connection))
}

fn unsupported(connection: &Connection) -> JobError {
    let name = connection.driver().name();
    JobError::invalid(format!("Backups aren't supported for {name} here."))
}

/// Whether it is for the programs. If not, it can only be a file with
/// statements.
pub fn is_archive(file: &Path) -> Result<bool, JobError> {
    let failed = |error| JobError::file(file, "read", &error);
    if std::fs::metadata(file).map_err(failed)?.is_dir() {
        return match file.join("toc.dat").exists() {
            true => Ok(true),
            false => Err(JobError::invalid(format!(
                "{} is a folder without a backup.",
                file.display()
            ))),
        };
    }
    let mut start = Vec::new();
    let mut input = std::io::Read::take(std::fs::File::open(file).map_err(failed)?, 512);
    std::io::Read::read_to_end(&mut input, &mut start).map_err(failed)?;
    let is_tar = start.starts_with(b"toc.dat\0");
    let is_file = crate::driver::ALL.iter().any(|it| it.starts_file(&start));
    Ok(start.starts_with(b"PGDMP") || is_tar || is_file)
}
