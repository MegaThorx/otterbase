//! What a step is about to do, and whether the user agreed to exactly that.

use otterbase_core::{
    Connection, ConnectionProfile, Environment,
    dialect::{Destruction, Risk, risks},
    schedule::{Step, checksum, fingerprint},
    transfer::{Control, Job, JobError, Sql, is_archive},
};

/// Why a job can't just run on a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The connection only reads, so it never can.
    ReadOnly,
    /// The user has to agree: it changes production.
    Production,
    /// It removes things. The word says from where.
    Destroys(&'static str, Destruction),
}

impl Need {
    /// The same rules in the window, on the command line, and for schedules.
    pub fn of(profile: &ConnectionProfile, risk: Risk) -> Option<Self> {
        if risk == Risk::Reads {
            return None;
        }
        if profile.params.read_only {
            // The session would refuse it as well.
            return Some(Self::ReadOnly);
        }
        let place = match profile.environment {
            Environment::Production => "production",
            Environment::Staging => "staging",
            _ => return None,
        };
        match risk {
            Risk::Destroys(what) => Some(Self::Destroys(place, what)),
            _ if profile.environment == Environment::Production => Some(Self::Production),
            _ => None,
        }
    }
}

/// A step that was looked at.
pub struct Work {
    /// With its file read, if it was one with SQL.
    pub job: Job,
    /// All that will run, as the user gets to see it.
    pub sql: String,
    /// What counts for the risk. The same, unless that is too much to show.
    pub counted: String,
    pub need: Option<Need>,
    /// Stands for all of this; see [`fingerprint`].
    pub mark: String,
}

impl Work {
    /// Reads what the step is about to do. `job` is that of the step, or the
    /// same with other names for its files, and `profile` what is known about
    /// the connection now: one that is open keeps what it was opened with.
    pub fn read(
        step: &Step,
        mut job: Job,
        profile: &ConnectionProfile,
        connection: &Connection,
        control: &Control,
    ) -> Result<Self, JobError> {
        if let Job::RunSql(run) = &mut job {
            // What is checked is what runs, even if the file changes.
            run.sql = Sql::Text(run.sql.read()?);
        }
        if let Some(problem) = job.problem(connection) {
            return Err(JobError::invalid(problem));
        }
        let sql = job.sql(connection, control)?;
        let found = risks(connection.dialect(), &sql).into_iter();
        let risk = found.map(|(_, risk)| risk).max().unwrap_or(Risk::Reads);
        let counted = sql.clone();
        let sql = match &job {
            // Nobody can look at all of it. Its checksum stands for it.
            Job::Restore(restore) if !is_archive(&restore.file)? => format!(
                "-- Everything in {}\n-- SHA-256 {}",
                restore.file.display(),
                checksum(&restore.file, control)?
            ),
            _ => sql,
        };
        Ok(Self {
            need: Need::of(profile, risk),
            mark: fingerprint(step, &profile.params, &sql),
            job,
            sql,
            counted,
        })
    }

    /// Whether the user has to be asked before it may run by itself.
    pub fn wants_consent(&self, step: &Step) -> bool {
        match self.need {
            None | Some(Need::ReadOnly) => false,
            Some(_) => step.agreed.as_ref() != Some(&self.mark),
        }
    }
}
