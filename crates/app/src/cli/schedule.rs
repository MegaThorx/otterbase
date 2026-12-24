//! The jobs that run by themselves. The system calls this at their time.

use std::{path::Path, time::SystemTime};

use otterbase_core::Core;
use otterbase_store::{RunState, Schedule, ScheduleRun, Store, StoreError, Vault, data_dir};
use uuid::Uuid;

use super::{Failure, args::ScheduleCommand, print, tell};
use crate::{
    schedule::{
        Runner, code, lock_folder, next_run,
        system::{self, System},
    },
    ui,
};

pub fn execute(command: &ScheduleCommand, quiet: bool) -> Result<u8, Failure> {
    let folder = match command {
        ScheduleCommand::Run { data, .. } => data.clone(),
        _ => None,
    };
    let folder = folder.or_else(data_dir);
    let folder = folder.ok_or_else(|| Failure::file("There is no home folder."))?;
    let failed = |error: StoreError| Failure::file(error.to_string());
    let (store, opened) = Store::open(Some(folder.clone()));
    opened.recv_blocking().map_err(failed)?;
    let list = store.schedules().list().recv_blocking().map_err(failed)?;
    match command {
        ScheduleCommand::List { json } => {
            let runs = store.schedules().last_runs().recv_blocking();
            let system = system::native(Some(folder));
            show(&list, &runs.map_err(failed)?, &*system, *json)
        }
        ScheduleCommand::Sync => {
            let known = store.schedules().ids().recv_blocking().map_err(failed)?;
            let system = system::native(Some(folder));
            if let Some(problem) = system.problem() {
                return Err(Failure::new(code::PROGRAM, problem));
            }
            system::sync(&*system, &list, &known)
                .map_err(|problem| Failure::new(code::PROGRAM, problem))?;
            if !quiet {
                let active = list.iter().filter(|job| !job.is_paused).count();
                let active = ui::count(active, "job starts by itself", "jobs start by themselves");
                tell(format_args!("{active}."));
            }
            Ok(0)
        }
        ScheduleCommand::Run { job, by_timer, .. } => {
            let id = find(&list, job)?;
            if *by_timer {
                let runs = store.schedules().last_runs().recv_blocking();
                if !is_time(&list, &runs.map_err(failed)?, &folder, id) {
                    return Ok(0);
                }
            }
            let core = Core::new().map_err(|error| {
                Failure::connection(format!("The network can't be used: {error}"))
            })?;
            // Even in a terminal: it behaves as it will when nobody is there.
            let vault = Vault::new(otterbase_store::unattended_keychain());
            let runner = Runner {
                core: &core,
                store: &store,
                vault: &vault,
                locks: lock_folder(&folder),
                interrupted: core.interrupted(),
            };
            let ended = runner.run(id, !by_timer);
            core.shut_down();
            match ended.state {
                RunState::Failed => Err(Failure::new(ended.code, ended.summary)),
                _ => {
                    if !quiet {
                        tell(&ended.summary);
                    }
                    Ok(ended.code)
                }
            }
        }
    }
}

/// Some systems also start jobs when it isn't their time.
fn is_time(list: &[Schedule], runs: &[ScheduleRun], folder: &Path, id: Uuid) -> bool {
    let job = list.iter().find(|job| job.id == id);
    let (Some(job), Some(told)) = (job, system::native(Some(folder.into())).told_at(id)) else {
        return true;
    };
    let last = runs.iter().find(|run| run.schedule == id);
    let last = last.map(|run| run.started);
    let now = jiff::ZonedDateTime::now();
    system::is_due(&job.plan.when, job.plan.catch_up, told, last, &now)
}

fn find(list: &[Schedule], name: &str) -> Result<Uuid, Failure> {
    if let Ok(id) = name.parse() {
        // It says itself if that one is gone.
        return Ok(id);
    }
    let mut found = list
        .iter()
        .filter(|job| job.plan.name.to_lowercase() == name.to_lowercase());
    match (found.next(), found.next()) {
        (Some(one), None) => Ok(one.id),
        (None, _) => Err(Failure::usage(format!(
            "There is no job “{name}”. “otterbase schedule list” shows them."
        ))),
        _ => Err(Failure::usage(format!(
            "Several jobs are called “{name}”. Use the id that “otterbase schedule list” shows."
        ))),
    }
}

fn state_name(state: RunState) -> &'static str {
    match state {
        RunState::Running => "running",
        RunState::Done => "done",
        RunState::Partial => "partial",
        RunState::Failed => "failed",
        RunState::Skipped => "skipped",
    }
}

fn show(
    list: &[Schedule],
    runs: &[ScheduleRun],
    system: &dyn System,
    json: bool,
) -> Result<u8, Failure> {
    let last = |job: &Schedule| runs.iter().find(|run| run.schedule == job.id);
    let seconds = |time: SystemTime| {
        let since = time.duration_since(SystemTime::UNIX_EPOCH);
        since.map_or(0, |since| since.as_secs())
    };
    // Only the system knows whether it will really start them. Not every one
    // knows when.
    let starts = system.next_runs().unwrap_or_default();
    let installed = system.installed().unwrap_or_default();
    let next = |job: &Schedule| {
        let ours = || {
            let is_told = installed.contains(&job.id) && system.told_at(job.id).is_some();
            is_told.then(|| next_run(&job.plan)).flatten()
        };
        let next = starts.get(&job.id).copied().or_else(ours);
        next.filter(|_| !job.is_paused)
    };
    let mut out = String::new();
    if json {
        let list: Vec<_> = list
            .iter()
            .map(|job| {
                serde_json::json!({
                    "id": job.id,
                    "name": job.plan.name,
                    "schedule": job.plan.when.describe(),
                    "paused": job.is_paused,
                    "next": next(job).map(seconds),
                    "last": last(job).map(|run| serde_json::json!({
                        "started": seconds(run.started),
                        "ended": run.ended.map(seconds),
                        "state": state_name(run.state),
                        "summary": run.summary,
                    })),
                })
            })
            .collect();
        out = serde_json::to_string_pretty(&list).unwrap_or_default();
        out.push('\n');
    } else {
        let width = list.iter().map(|job| job.plan.name.chars().count()).max();
        let width = width.unwrap_or(0);
        for job in list {
            let next = match (job.is_paused, next(job)) {
                (true, _) => "paused".into(),
                (false, Some(next)) => format!("next {}", ui::moment(next)),
                (false, None) => "doesn't start by itself".into(),
            };
            let last = last(job).map_or("not run yet".into(), |run| {
                format!(
                    "last {}: {}",
                    ui::moment(run.started),
                    state_name(run.state)
                )
            });
            let when = job.plan.when.describe();
            let name = &job.plan.name;
            out.push_str(&format!(
                "{name:width$}  {when}  {next}  {last}  {}\n",
                job.id
            ));
        }
    }
    print(&out)?;
    Ok(0)
}
