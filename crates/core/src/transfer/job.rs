//! Any job as plain data.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{
    Backup, BackupTools, Control, Export, Exported, Generate, Import, JobError, Restore, RunSql,
    Running, Source, Target, is_archive,
};
use crate::{
    Connection,
    compare::{CompareSchemas, Copy, Other, SyncRows, TakeSnapshot, Wanted},
    dialect::{Risk, risks},
};

/// Work that can be saved, and run on any connection it fits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Job {
    RunSql(RunSql),
    Export(Export),
    Import(Import),
    Backup(Backup),
    Restore(Restore),
    Generate(Generate),
    CompareSchemas(CompareSchemas),
    SyncRows(SyncRows),
    Copy(Copy),
    Snapshot(TakeSnapshot),
}

/// What a job did, in words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub summary: String,
    /// What the user should know, although it worked.
    pub notes: Vec<String>,
    /// Some of it was left out because of errors.
    pub is_partial: bool,
    /// What it wrote. A backup can be a folder.
    pub files: Vec<PathBuf>,
}

impl Job {
    /// What is wrong with the job itself.
    pub fn problem(&self, connection: &Connection) -> Option<String> {
        match self {
            Self::RunSql(job) => job.problem(),
            Self::Export(job) => job.problem(),
            Self::Import(job) => job.problem(connection.dialect()),
            Self::Backup(job) => job.problem(),
            Self::Restore(job) => job.problem(),
            Self::Generate(job) => job.problem(),
            Self::CompareSchemas(job) => job.problem(),
            Self::SyncRows(job) => job.problem(),
            Self::Copy(job) => job.copy.problem(),
            Self::Snapshot(_) => None,
        }
    }

    /// The connection that the job reads from, besides the one that it runs
    /// on. It has to be opened and handed over before anything else.
    pub fn other(&mut self) -> Option<&mut Other> {
        match self {
            Self::CompareSchemas(CompareSchemas {
                wanted: Wanted::Connection(other),
                ..
            }) => Some(other),
            Self::SyncRows(job) => Some(&mut job.from),
            Self::Copy(job) => Some(&mut job.from),
            _ => None,
        }
    }

    /// The SQL that a user should agree to before it runs. This reads files.
    pub fn sql(&self, connection: &Connection, control: &Control) -> Result<String, JobError> {
        let dialect = connection.dialect();
        Ok(match self {
            Self::RunSql(job) => job.sql.read()?,
            Self::Export(job) => {
                let queries = job.sources.iter().filter_map(|source| match source {
                    Source::Query { sql, .. } => Some(sql.as_str()),
                    Source::Table { .. } => None,
                });
                queries.collect::<Vec<_>>().join(";\n")
            }
            Self::Import(job) => job.statements(dialect).join(";\n"),
            Self::Backup(_) => String::new(),
            Self::Restore(job) => match is_archive(&job.file)? {
                true => {
                    let tools: &dyn BackupTools = super::backup::tools(connection)?;
                    let folder = job.programs.as_deref();
                    let archive = tools.contents(&job.file, folder, control)?;
                    job.statements(&archive, dialect).join(";\n")
                }
                // Such a file can hold anything, and may be too long to look
                // at in advance.
                false => "drop schema restored".into(),
            },
            Self::Generate(job) => job.statements(dialect).join(";\n"),
            Self::CompareSchemas(job) => job.sql(connection, control)?,
            Self::SyncRows(job) => job.sql(connection, control)?,
            Self::Copy(job) => job.sql(connection, control)?,
            Self::Snapshot(_) => String::new(),
        })
    }

    /// The worst that can happen to what is there, judged by the text alone.
    pub fn risk(&self, connection: &Connection, control: &Control) -> Result<Risk, JobError> {
        let sql = self.sql(connection, control)?;
        let found = risks(connection.dialect(), &sql).into_iter();
        Ok(found.map(|(_, risk)| risk).max().unwrap_or(Risk::Reads))
    }

    pub fn start(self, connection: Connection) -> Running<Report> {
        Running::start(move |control| self.run(&connection, control))
    }

    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Report, JobError> {
        let mut report = Report::default();
        report.summary = match self {
            Self::RunSql(job) => {
                let ran = job.run(connection, control)?;
                if let Target::File(path) = &job.target {
                    report.files.push(path.clone());
                }
                let statements = count(ran.statements, "statement");
                format!("{statements} run, {} returned", count(ran.rows, "row"))
            }
            Self::Export(job) => {
                return Ok(job.run(connection, control)?.into());
            }
            Self::Import(job) => {
                let done = job.run(connection, control)?;
                report.notes = done.notes;
                report.is_partial = done.bad > 0;
                let mut summary = format!("{} imported", count(done.written, "row"));
                if done.skipped > 0 {
                    summary += &format!(", {} there already", done.skipped);
                }
                if done.bad > 0 {
                    summary += &format!(", {} left out", done.bad);
                }
                for bad in &done.examples {
                    report
                        .notes
                        .push(format!("Line {}: {}", bad.line, bad.reason));
                }
                summary
            }
            Self::Backup(job) => {
                let size = job.run(connection, control)?;
                report.files.push(job.target.clone());
                format!("Backed up, {}", bytes(size))
            }
            Self::Restore(job) => {
                report.notes = job.run(connection, control)?;
                report.is_partial = !report.notes.is_empty();
                match report.is_partial {
                    true => "Restored with errors".into(),
                    false => "Restored".into(),
                }
            }
            Self::Generate(job) => {
                format!("{} written", count(job.run(connection, control)?, "row"))
            }
            Self::CompareSchemas(job) => return job.run(connection, control),
            Self::SyncRows(job) => return job.run(connection, control),
            Self::Copy(job) => return job.run(connection, control),
            Self::Snapshot(job) => return job.run(connection, control),
        };
        Ok(report)
    }
}

impl From<Exported> for Report {
    fn from(done: Exported) -> Self {
        let size = match done.bytes {
            0 => String::new(),
            size => format!(", {}", bytes(size)),
        };
        Self {
            summary: format!("{} exported{size}", count(done.rows, "row")),
            notes: done.notes,
            is_partial: false,
            files: done.files,
        }
    }
}

/// `1 row`, `12,000 rows`.
pub(crate) fn count(number: u64, what: &str) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    let end = if number == 1 { "" } else { "s" };
    format!("{text} {what}{end}")
}

/// A size as people read it, written as everywhere else in the app.
fn bytes(size: u64) -> String {
    if size < 1024 {
        return count(size, "byte");
    }
    let mut size = size as f64 / 1024.0;
    for unit in ["KB", "MB", "GB"] {
        if size < 1024.0 {
            return format!("{size:.1} {unit}");
        }
        size /= 1024.0;
    }
    format!("{size:.1} TB")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_are_plain_data() {
        let text = r#"{"backup": {"target": "/tmp/a", "schemas": ["public"]}}"#;
        let job: Job = serde_json::from_str(text).unwrap();
        let Job::Backup(backup) = &job else {
            panic!("{job:?}")
        };
        assert!(backup.owners && backup.jobs == 1);
        let again = serde_json::to_string(&job).unwrap();
        assert_eq!(serde_json::from_str::<Job>(&again).unwrap(), job);
        assert_eq!(bytes(999), "999 bytes");
        assert_eq!(bytes(1_234_567), "1.2 MB");
        assert_eq!(bytes(1024), "1.0 KB");
        assert_eq!(count(1, "row"), "1 row");
        assert_eq!(count(50_000, "row"), "50,000 rows");
    }
}
