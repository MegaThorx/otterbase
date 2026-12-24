use std::time::{Duration, SystemTime, UNIX_EPOCH};

use otterbase_core::schedule::{Plan, Written};
use rusqlite::{Row, params};
use uuid::Uuid;

use crate::{Reply, Store, StoreError};

/// Runs that are kept for each job.
const RUNS: i64 = 200;

/// Jobs that run by themselves, what became of them, and what they wrote.
///
/// The window and the command line use them at the same time, each in a
/// process of its own.
pub struct Schedules<'a>(&'a Store);

#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    pub id: Uuid,
    pub plan: Plan,
    pub is_paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunState {
    Running,
    Done,
    /// It worked, but something was left out.
    Partial,
    Failed,
    /// The run before it wasn't over.
    Skipped,
}

impl RunState {
    const ALL: [(Self, &str); 5] = [
        (Self::Running, "running"),
        (Self::Done, "done"),
        (Self::Partial, "partial"),
        (Self::Failed, "failed"),
        (Self::Skipped, "skipped"),
    ];

    /// Written into the file, so it never changes.
    fn name(self) -> &'static str {
        let found = Self::ALL.iter().find(|(state, _)| *state == self);
        found.map_or("failed", |(_, name)| name)
    }

    fn of(name: &str) -> Self {
        let found = Self::ALL.iter().find(|(_, other)| *other == name);
        found.map_or(Self::Failed, |(state, _)| *state)
    }
}

/// One time that a job ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleRun {
    pub id: i64,
    pub schedule: Uuid,
    pub started: SystemTime,
    pub ended: Option<SystemTime>,
    pub by_hand: bool,
    pub state: RunState,
    pub summary: String,
    pub log: String,
    pub is_seen: bool,
}

impl Store {
    pub fn schedules(&self) -> Schedules<'_> {
        Schedules(self)
    }
}

impl Schedules<'_> {
    pub fn list(&self) -> Reply<Vec<Schedule>> {
        self.0.run(|db| {
            let mut statement =
                db.prepare("select id, plan, is_paused from schedules order by created, rowid")?;
            let mut rows = statement.query([])?;
            let mut found = Vec::new();
            while let Some(row) = rows.next()? {
                found.extend(read(row)?);
            }
            Ok(found)
        })
    }

    /// All of them, also those that a newer version made and this one can't
    /// read.
    pub fn ids(&self) -> Reply<Vec<Uuid>> {
        self.0.run(|db| {
            let mut statement = db.prepare("select id from schedules")?;
            let ids = statement.query_map([], |row| row.get::<_, String>(0))?;
            let ids: Vec<_> = ids.collect::<Result<_, _>>()?;
            Ok(ids.iter().filter_map(|id| id.parse().ok()).collect())
        })
    }

    pub fn get(&self, id: Uuid) -> Reply<Option<Schedule>> {
        self.0.run(move |db| {
            let mut statement =
                db.prepare("select id, plan, is_paused from schedules where id = ?")?;
            let mut rows = statement.query([id.to_string()])?;
            Ok(match rows.next()? {
                Some(row) => read(row)?,
                None => None,
            })
        })
    }

    pub fn save(&self, schedule: &Schedule) -> Reply<()> {
        let schedule = schedule.clone();
        self.0.run(move |db| {
            db.execute(
                "insert into schedules (id, plan, is_paused) values (?, ?, ?)
                 on conflict (id) do update set plan = excluded.plan,
                   is_paused = excluded.is_paused",
                params![
                    schedule.id.to_string(),
                    serde_json::to_string(&schedule.plan)?,
                    schedule.is_paused,
                ],
            )?;
            Ok(())
        })
    }

    /// Also forgets its runs. The files that it wrote stay where they are.
    pub fn delete(&self, id: Uuid) -> Reply<()> {
        self.0.run(move |db| {
            db.execute("delete from schedules where id = ?", [id.to_string()])?;
            Ok(())
        })
    }

    /// The newest runs of a job first.
    pub fn runs(&self, schedule: Uuid) -> Reply<Vec<ScheduleRun>> {
        self.0.run(move |db| {
            let mut statement = db.prepare(&format!(
                "{RUN} where schedule_id = ? order by id desc limit {RUNS}"
            ))?;
            let rows = statement.query_map([schedule.to_string()], read_run)?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// The newest run of each job, without its log.
    pub fn last_runs(&self) -> Reply<Vec<ScheduleRun>> {
        self.0.run(|db| {
            let mut statement = db.prepare(
                "select id, schedule_id, started, ended, by_hand, state, summary, '', is_seen
                 from schedule_runs
                 where id in (select max(id) from schedule_runs group by schedule_id)",
            )?;
            let rows = statement.query_map([], read_run)?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// Takes down that a run has begun, and returns its number. A run that is
    /// over at once, because it was skipped, has another state.
    pub fn begin(
        &self,
        schedule: Uuid,
        by_hand: bool,
        state: RunState,
        summary: &str,
    ) -> Reply<i64> {
        let summary = summary.to_owned();
        self.0.run(move |db| {
            let now = millis(SystemTime::now());
            let ended = (state != RunState::Running).then_some(now);
            let id = schedule.to_string();
            let transaction = db.transaction()?;
            transaction.execute(
                "insert into schedule_runs (schedule_id, started, ended, by_hand, state, summary)
                 values (?, ?, ?, ?, ?, ?)",
                params![id, now, ended, by_hand, state.name(), summary],
            )?;
            let run = transaction.last_insert_rowid();
            transaction.execute(
                "delete from schedule_runs where schedule_id = ?1 and id not in
                   (select id from schedule_runs where schedule_id = ?1
                    order by id desc limit ?2)",
                params![id, RUNS],
            )?;
            transaction.commit()?;
            Ok(run)
        })
    }

    /// How far a run is. `log` is all of it.
    pub fn progress(&self, run: i64, summary: &str, log: &str) -> Reply<()> {
        let (summary, log) = (summary.to_owned(), log.to_owned());
        self.0.run(move |db| {
            db.execute(
                "update schedule_runs set summary = ?, log = ? where id = ? and state = 'running'",
                params![summary, log, run],
            )?;
            Ok(())
        })
    }

    pub fn finish(&self, run: i64, state: RunState, summary: &str, log: &str) -> Reply<()> {
        let (summary, log) = (summary.to_owned(), log.to_owned());
        self.0.run(move |db| {
            db.execute(
                "update schedule_runs set ended = ?, state = ?, summary = ?, log = ? where id = ?",
                params![millis(SystemTime::now()), state.name(), summary, log, run],
            )?;
            Ok(())
        })
    }

    /// Ends runs of a job that can't be going any longer. Whoever calls this
    /// holds the lock that a running one would have.
    pub fn end_lost(&self, schedule: Uuid, summary: &str) -> Reply<()> {
        let summary = summary.to_owned();
        self.0.run(move |db| {
            db.execute(
                "update schedule_runs set state = 'failed', summary = ?, ended = started
                 where schedule_id = ? and state = 'running'",
                params![summary, schedule.to_string()],
            )?;
            Ok(())
        })
    }

    /// Runs that didn't work as they should, and that the user doesn't know
    /// of. The oldest first, without their logs.
    pub fn unseen(&self) -> Reply<Vec<ScheduleRun>> {
        self.0.run(|db| {
            let mut statement = db.prepare(
                "select id, schedule_id, started, ended, by_hand, state, summary, '', is_seen
                 from schedule_runs where state in ('failed', 'partial') and not is_seen
                 order by id",
            )?;
            let rows = statement.query_map([], read_run)?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    pub fn mark_seen(&self, runs: Vec<i64>) -> Reply<()> {
        self.0.run(move |db| {
            let transaction = db.transaction()?;
            for run in runs {
                transaction.execute("update schedule_runs set is_seen = 1 where id = ?", [run])?;
            }
            transaction.commit()?;
            Ok(())
        })
    }

    /// Remembers what a step wrote in a run.
    pub fn add_files(
        &self,
        schedule: Uuid,
        step: Uuid,
        run: i64,
        files: Vec<Written>,
    ) -> Reply<()> {
        self.0.run(move |db| {
            let transaction = db.transaction()?;
            for file in files {
                transaction.execute(
                    "insert into schedule_files (schedule_id, step_id, run_id, file)
                     values (?, ?, ?, ?)",
                    params![
                        schedule.to_string(),
                        step.to_string(),
                        run,
                        serde_json::to_string(&file)?
                    ],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
    }

    /// What a step wrote and nobody deleted for it, by run, the newest first.
    pub fn files(&self, schedule: Uuid, step: Uuid) -> Reply<Vec<(i64, Vec<Written>)>> {
        self.0.run(move |db| {
            let mut statement = db.prepare(
                "select run_id, file from schedule_files
                 where schedule_id = ? and step_id = ? order by run_id desc, id",
            )?;
            let rows = statement
                .query_map(params![schedule.to_string(), step.to_string()], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?;
            let mut runs: Vec<(i64, Vec<Written>)> = Vec::new();
            for row in rows {
                let (run, file) = row?;
                let Ok(file) = serde_json::from_str(&file) else {
                    continue;
                };
                match runs.last_mut() {
                    Some((last, files)) if *last == run => files.push(file),
                    _ => runs.push((run, vec![file])),
                }
            }
            Ok(runs)
        })
    }

    /// The job has nothing to do with these files any longer.
    pub fn forget_files(&self, schedule: Uuid, step: Uuid, runs: Vec<i64>) -> Reply<()> {
        self.0.run(move |db| {
            let transaction = db.transaction()?;
            for run in runs {
                transaction.execute(
                    "delete from schedule_files
                     where schedule_id = ? and step_id = ? and run_id = ?",
                    params![schedule.to_string(), step.to_string(), run],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
    }
}

const RUN: &str = "select id, schedule_id, started, ended, by_hand, state, summary, log, is_seen
    from schedule_runs";

fn read_run(row: &Row) -> rusqlite::Result<ScheduleRun> {
    let schedule: String = row.get(1)?;
    let state: String = row.get(5)?;
    Ok(ScheduleRun {
        id: row.get(0)?,
        schedule: schedule.parse().unwrap_or_default(),
        started: moment(row.get(2)?),
        ended: row.get::<_, Option<i64>>(3)?.map(moment),
        by_hand: row.get(4)?,
        state: RunState::of(&state),
        summary: row.get(6)?,
        log: row.get(7)?,
        is_seen: row.get(8)?,
    })
}

/// `None` for what a newer version wrote and this one can't understand.
fn read(row: &Row) -> Result<Option<Schedule>, StoreError> {
    let (id, plan): (String, String) = (row.get(0)?, row.get(1)?);
    let (Ok(id), Ok(plan)) = (id.parse(), serde_json::from_str(&plan)) else {
        return Ok(None);
    };
    Ok(Some(Schedule {
        id,
        plan,
        is_paused: row.get(2)?,
    }))
}

fn millis(time: SystemTime) -> i64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_millis() as i64
}

fn moment(millis: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis.max(0) as u64)
}
