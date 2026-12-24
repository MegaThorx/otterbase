use std::path::{Path, PathBuf};

use aws_lc_rs::digest;
use jiff::ZonedDateTime;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::When;
use crate::{
    ConnectionParams,
    compare::{CompareSchemas, IfThere, SyncRows, Then, Wanted},
    transfer::{ImportMode, Job, Target},
};

/// The most files that can be kept.
pub const KEEP_MAX: u32 = 1000;

/// What runs by itself, and when. It never holds a password.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub name: String,
    pub when: When,
    /// Runs as soon as possible if the computer was off at the time.
    #[serde(default = "yes")]
    pub catch_up: bool,
    /// One after another.
    pub steps: Vec<Step>,
    /// Goes on with the next step after one that failed.
    #[serde(default)]
    pub go_on: bool,
    #[serde(default)]
    pub mail: Option<MailRule>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// Its files are remembered under this.
    pub id: Uuid,
    pub connection: Uuid,
    /// For messages, also when the connection is gone.
    #[serde(default)]
    pub connection_name: String,
    /// Names of files in it can hold [`TOKENS`].
    pub job: Job,
    /// Deletes files of earlier runs of this step but for so many. `None`
    /// keeps all.
    #[serde(default)]
    pub keep: Option<u32>,
    /// The [`fingerprint`] of what the user agreed to, if that was needed.
    #[serde(default)]
    pub agreed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailRule {
    pub when: MailWhen,
    pub to: Vec<String>,
    #[serde(default)]
    pub attach: Attach,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailWhen {
    Failure,
    Success,
    Always,
}

impl MailWhen {
    pub fn wants(self, has_failed: bool) -> bool {
        match self {
            Self::Failure => has_failed,
            Self::Success => !has_failed,
            Self::Always => true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attach {
    #[default]
    Nothing,
    /// The files the run wrote, unless they are too large.
    Files,
}

impl Plan {
    /// What is wrong with it, as far as it can be told without a database.
    pub fn problem(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("Give the job a name.".into());
        }
        if let Err(problem) = self.when.times() {
            return Some(problem);
        }
        if self.steps.is_empty() {
            return Some("Add at least one step.".into());
        }
        for step in &self.steps {
            if step
                .keep
                .is_some_and(|keep| !(1..=KEEP_MAX).contains(&keep))
            {
                return Some(format!("Keep between 1 and {KEEP_MAX} files."));
            }
        }
        let rule = self.mail.as_ref()?;
        rule.to
            .is_empty()
            .then(|| "Enter who gets the mail.".into())
    }
}

impl Step {
    /// The file or folder that the step writes, with its tokens.
    pub fn target(&self) -> Option<&Path> {
        match &self.job {
            Job::Export(job) => path_of(&job.target),
            Job::RunSql(job) => path_of(&job.target),
            Job::Backup(job) => Some(&job.target),
            Job::Snapshot(job) => Some(&job.path),
            Job::CompareSchemas(CompareSchemas { then, .. })
            | Job::SyncRows(SyncRows { then, .. }) => match then {
                Then::Write { path, .. } => Some(path),
                Then::Report | Then::Run => None,
            },
            Job::Import(_) | Job::Restore(_) | Job::Generate(_) | Job::Copy(_) => None,
        }
    }

    pub fn set_target(&mut self, path: PathBuf) {
        self.job = with_target(self.job.clone(), path);
    }

    /// The job with the names of its files as they are at this moment.
    pub fn job_at(&self, now: &ZonedDateTime) -> Job {
        let mut job = match self.target() {
            Some(target) => with_target(self.job.clone(), fill_name(target, now)),
            None => self.job.clone(),
        };
        // The same rows again would clash with those of the run before.
        if let Job::Generate(job) = &mut job
            && !job.truncate
        {
            job.seed = job.seed.wrapping_add(now.timestamp().as_second() as u64);
        }
        job
    }

    /// What it reads or adds, if the title doesn't say it and there is
    /// nothing to change about it.
    pub fn details(&self) -> Option<String> {
        match &self.job {
            Job::Import(job) => {
                let rows = match (job.truncate, &job.mode) {
                    (true, _) => "Each run empties the table and fills it again.",
                    (_, ImportMode::Insert) => "Each run adds all rows of the file.",
                    (_, ImportMode::Skip) => "Each run adds the rows that aren't there yet.",
                    (_, ImportMode::Update { .. }) => {
                        "Each run changes the rows that are there, and adds the others."
                    }
                };
                Some(format!("Reads {}. {rows}", job.file.display()))
            }
            Job::Restore(job) => Some(format!("Reads {}.", job.file.display())),
            Job::Generate(job) => Some(match job.truncate {
                true => format!("Each run empties the table and adds {} rows.", job.rows),
                false => format!("Each run adds {} other rows.", job.rows),
            }),
            Job::CompareSchemas(job) => Some(match (&job.wanted, &job.then) {
                (Wanted::Connection(other), then) => format!(
                    "Compares with {}{}",
                    other.name,
                    after(then, " and changes what is different.")
                ),
                (Wanted::Snapshot(path) | Wanted::Script(path), then) => format!(
                    "Compares with {}{}",
                    path.display(),
                    after(then, " and changes what is different.")
                ),
            }),
            Job::SyncRows(job) => Some(format!(
                "Compares with {}{}",
                job.from.name,
                after(&job.then, " and takes over what is different.")
            )),
            Job::Copy(job) => {
                let there = match job.copy.if_there {
                    IfThere::Fail => "Fails if a table is there already.",
                    IfThere::Append => "Each run adds all rows.",
                    IfThere::Empty => "Each run empties the tables and fills them again.",
                    IfThere::Replace => "Each run drops the tables and makes them again.",
                };
                Some(format!("Reads from {}. {there}", job.from.name))
            }
            Job::RunSql(_) | Job::Export(_) | Job::Backup(_) | Job::Snapshot(_) => None,
        }
    }

    /// In a few words, such as `Back up`.
    pub fn title(&self) -> String {
        match &self.job {
            Job::RunSql(_) => "Run SQL".into(),
            Job::Export(job) => match &job.sources[..] {
                [one] => format!("Export {}", one.name()),
                many => format!("Export {} tables", many.len()),
            },
            Job::Import(job) => format!("Import into {}", job.table.name),
            Job::Backup(_) => "Back up".into(),
            Job::Restore(_) => "Restore a backup".into(),
            Job::Generate(job) => format!("Test data for {}", job.table.name),
            Job::CompareSchemas(job) => match job.then {
                Then::Run => "Update schemas".into(),
                _ => "Compare schemas".into(),
            },
            Job::SyncRows(job) => {
                let what = if job.then == Then::Run {
                    "Sync"
                } else {
                    "Compare"
                };
                match &job.tables[..] {
                    [one] => format!("{what} {}", one.now.name),
                    many => format!("{what} {} tables", many.len()),
                }
            }
            Job::Copy(job) => match &job.copy.tables[..] {
                [one] => format!("Copy {}", one.from.name),
                many => format!("Copy {} tables", many.len()),
            },
            Job::Snapshot(_) => "Save a snapshot".into(),
        }
    }
}

fn after(then: &Then, run: &'static str) -> &'static str {
    match then {
        Then::Run => run,
        Then::Report | Then::Write { .. } => ".",
    }
}

fn path_of(target: &Target) -> Option<&Path> {
    match target {
        Target::File(path) => Some(path),
        Target::Stdout => None,
    }
}

fn with_target(mut job: Job, path: PathBuf) -> Job {
    match &mut job {
        Job::Export(job) => job.target = Target::File(path),
        Job::RunSql(job) => job.target = Target::File(path),
        Job::Backup(job) => job.target = path,
        Job::Snapshot(job) => job.path = path,
        Job::CompareSchemas(CompareSchemas { then, .. }) | Job::SyncRows(SyncRows { then, .. }) => {
            if let Then::Write { path: old, .. } = then {
                *old = path;
            }
        }
        Job::Import(_) | Job::Restore(_) | Job::Generate(_) | Job::Copy(_) => {}
    }
    job
}

/// One of [`TOKENS`].
pub type Mark = (&'static str, &'static str);

/// What names of files can hold, and how it is written, for `strftime`.
pub const TOKENS: [Mark; 6] = [
    ("{date}", "%Y-%m-%d"),
    ("{time}", "%H-%M-%S"),
    ("{year}", "%Y"),
    ("{month}", "%m"),
    ("{day}", "%d"),
    ("{weekday}", "%A"),
];

/// Puts the moment into a name. Other braces stay as they are.
pub fn fill_name(path: &Path, now: &ZonedDateTime) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_owned();
    };
    let mut text = text.to_owned();
    for (token, format) in TOKENS {
        if text.contains(token) {
            text = text.replace(token, &now.strftime(format).to_string());
        }
    }
    text.into()
}

/// Stands for exactly this work on exactly this server. `sql` is all that
/// [`Job::sql`] gave for it, so a file with SQL counts with its content.
pub fn fingerprint(step: &Step, params: &ConnectionParams, sql: &str) -> String {
    let job = serde_json::to_string(&step.job).unwrap_or_default();
    let mut hash = digest::Context::new(&digest::SHA256);
    let id = step.connection.to_string();
    let target = params.password_target();
    for part in ["1", &id, &target, &params.database, &job, sql] {
        // With its length, no two lists of parts look the same.
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    super::files::hex(hash.finish().as_ref())
}

#[cfg(test)]
mod tests {
    use jiff::{civil::date, tz::TimeZone};

    use super::*;
    use crate::{
        schedule::Clock,
        transfer::{Backup, ExportFormat, IfExists, RunSql, Sql},
    };

    fn sql_step(sql: &str) -> Step {
        Step {
            id: Uuid::new_v4(),
            connection: Uuid::nil(),
            connection_name: "Shop".into(),
            job: Job::RunSql(RunSql {
                sql: Sql::Text(sql.into()),
                format: ExportFormat::Csv(Default::default()),
                target: Target::Stdout,
                if_exists: IfExists::Fail,
                transaction: false,
            }),
            keep: None,
            agreed: None,
        }
    }

    #[test]
    fn names_get_the_date() {
        let now = date(2026, 12, 4).at(3, 5, 9, 0);
        let now = now.to_zoned_datetime(TimeZone::UTC).unwrap();
        let name = |text: &str| fill_name(Path::new(text), &now).display().to_string();
        assert_eq!(name("/a/shop-{date}.dump"), "/a/shop-2026-12-04.dump");
        assert_eq!(name("{year}/{month}/{day}_{time}"), "2026/12/04_03-05-09");
        assert_eq!(name("{weekday}{other}%d"), "Friday{other}%d");
        let mut step = sql_step("");
        assert_eq!(step.job_at(&now), step.job);
        step.job = Job::Backup(Backup::new("/b/{date}".into()));
        let Job::Backup(backup) = step.job_at(&now) else {
            panic!("still a backup")
        };
        assert_eq!(backup.target, Path::new("/b/2026-12-04"));
    }

    #[test]
    fn a_fingerprint_changes_with_the_work() {
        let step = sql_step("delete from a");
        let (here, _) = crate::parse_url("postgres://u@one/db").unwrap();
        let (there, _) = crate::parse_url("postgres://u@two/db").unwrap();
        let first = fingerprint(&step, &here, "delete from a");
        assert_eq!(first.len(), 64);
        let mut same = step.clone();
        (same.keep, same.connection_name) = (Some(3), "Renamed".into());
        assert_eq!(first, fingerprint(&same, &here, "delete from a"));
        assert_ne!(first, fingerprint(&step, &here, "delete from b"));
        assert_ne!(first, fingerprint(&step, &there, "delete from a"));
        let mut other = step.clone();
        other.connection = Uuid::new_v4();
        assert_ne!(first, fingerprint(&other, &here, "delete from a"));
        let other = sql_step("delete from b");
        assert_ne!(first, fingerprint(&other, &here, "delete from a"));
    }

    #[test]
    fn plans_are_plain_data() {
        let mut plan = Plan {
            name: "Nightly".into(),
            when: When::Daily {
                at: Clock::new(3, 0),
            },
            catch_up: true,
            steps: Vec::new(),
            go_on: false,
            mail: None,
        };
        assert!(plan.problem().unwrap().contains("step"));
        plan.steps.push(sql_step("select 1"));
        assert_eq!(plan.problem(), None);
        plan.steps[0].keep = Some(0);
        assert!(plan.problem().is_some());
        plan.steps[0].keep = Some(7);
        plan.mail = Some(MailRule {
            when: MailWhen::Failure,
            to: Vec::new(),
            attach: Attach::Nothing,
        });
        assert!(plan.problem().is_some());
        let text = serde_json::to_string(&plan).unwrap();
        assert!(text.contains(r#""at":"03:00""#), "{text}");
        assert_eq!(serde_json::from_str::<Plan>(&text).unwrap(), plan);
    }
}
