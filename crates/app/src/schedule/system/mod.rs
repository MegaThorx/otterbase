//! What starts the jobs at their time while the app is closed. Every platform
//! has something of its own for that, so the rest of the app only knows
//! [`System`]. Its methods wait for other programs: never call them on the
//! interface thread.

mod due;
mod files;
// Tests of both run everywhere, with something in place of the system.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod launchd;
#[cfg(target_os = "linux")]
mod systemd;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod task_scheduler;

#[cfg(test)]
pub mod fake;

pub use due::is_due;

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::SystemTime};

#[cfg(test)]
use otterbase_core::schedule::Clock;
use otterbase_core::schedule::When;
use otterbase_store::Schedule;
use uuid::Uuid;

/// What the system has to know about a job. What it does stays in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: Uuid,
    pub when: When,
    /// Runs it later if the computer was off at its time.
    pub catch_up: bool,
}

impl Entry {
    fn of(schedule: &Schedule) -> Self {
        Self {
            id: schedule.id,
            when: schedule.plan.when.clone(),
            catch_up: schedule.plan.catch_up,
        }
    }
}

/// How the program is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    /// Only if it isn't where it always is.
    pub data: Option<PathBuf>,
}

impl Program {
    pub fn current() -> Result<Self, String> {
        // An AppImage is mounted somewhere else each time.
        let image = std::env::var_os("APPIMAGE").map(PathBuf::from);
        let path = match image {
            Some(path) => path,
            None => std::env::current_exe()
                .map_err(|error| format!("The program can't find itself: {error}"))?,
        };
        let data = std::env::var_os("OTTERBASE_DATA_DIR").map(PathBuf::from);
        let data = data.map(std::path::absolute).transpose();
        let data = data.map_err(|error| format!("The data folder can't be found: {error}"))?;
        Ok(Self { path, data })
    }

    /// The line that runs a job at its time, for systems that can't set
    /// variables.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    fn arguments(&self, id: Uuid) -> Result<Vec<String>, String> {
        let mut words = vec![text(&self.path)?];
        words.extend(["schedule", "run"].map(ToOwned::to_owned));
        words.extend([id.to_string(), "--by-timer".into()]);
        words.extend(self.data_arguments()?.into_iter().flatten());
        Ok(words)
    }

    #[cfg_attr(target_os = "linux", allow(dead_code))]
    fn data_arguments(&self) -> Result<Option<[String; 2]>, String> {
        let data = self.data.as_deref().map(text).transpose()?;
        Ok(data.map(|data| ["--data".into(), data]))
    }
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn text(path: &std::path::Path) -> Result<String, String> {
    let text = path.to_str();
    let text = text.filter(|text| !text.contains(char::is_control));
    let text = text.ok_or_else(|| format!("The system can't use this path: {}", path.display()));
    text.map(ToOwned::to_owned)
}

pub trait System: Send + Sync {
    /// Why jobs can't start by themselves here.
    fn problem(&self) -> Option<String>;

    /// Something the user should know although it works.
    fn hint(&self) -> Option<String> {
        None
    }

    /// Makes the system start this job from now on. Does nothing if it does
    /// so already, and never makes up for a time before now if the times are
    /// new.
    fn install(&self, entry: &Entry) -> Result<(), String>;

    fn remove(&self, id: Uuid) -> Result<(), String>;

    /// The jobs of this program and data folder that the system starts.
    fn installed(&self) -> Result<Vec<Uuid>, String>;

    /// When each of them starts next.
    fn next_runs(&self) -> Result<HashMap<Uuid, SystemTime>, String>;

    /// When it was told the times of a job, if it can start one at other
    /// times as well. Then [`is_due`] has to be asked.
    fn told_at(&self, _: Uuid) -> Option<SystemTime> {
        None
    }
}

/// Brings the system in line with the store. `known` has every job that there
/// is, also those that this version can't read: they stay as they are.
pub fn sync(system: &dyn System, jobs: &[Schedule], known: &[Uuid]) -> Result<(), String> {
    let installed = system.installed()?;
    let mut problems = Vec::new();
    for job in jobs.iter().filter(|job| !job.is_paused) {
        problems.extend(system.install(&Entry::of(job)).err());
    }
    for id in installed {
        let is_paused = jobs.iter().any(|job| job.id == id && job.is_paused);
        if is_paused || !known.contains(&id) {
            problems.extend(system.remove(id).err());
        }
    }
    match problems.is_empty() {
        true => Ok(()),
        false => Err(problems.swap_remove(0)),
    }
}

/// The one of this computer, for the jobs in this data folder.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn native(data: Option<PathBuf>) -> Arc<dyn System> {
    #[cfg(target_os = "linux")]
    let system = systemd::Systemd::native();
    #[cfg(target_os = "macos")]
    let system = launchd::Launchd::native();
    #[cfg(windows)]
    let system = task_scheduler::TaskScheduler::native(data);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let system = Nothing;
    Arc::new(system)
}

/// Where nothing is known that could start a job.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
struct Nothing;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
impl System for Nothing {
    fn problem(&self) -> Option<String> {
        Some("Jobs can't start by themselves on this system yet. You can run them by hand.".into())
    }

    fn install(&self, _: &Entry) -> Result<(), String> {
        Err(self.problem().unwrap_or_default())
    }

    fn remove(&self, _: Uuid) -> Result<(), String> {
        Ok(())
    }

    fn installed(&self) -> Result<Vec<Uuid>, String> {
        Ok(Vec::new())
    }

    fn next_runs(&self) -> Result<HashMap<Uuid, SystemTime>, String> {
        Ok(HashMap::new())
    }
}

/// Times of every kind.
#[cfg(test)]
fn test_whens() -> Vec<When> {
    const AT: Clock = Clock::new(3, 5);
    let mut whens = vec![
        When::Daily { at: AT },
        When::Weekly {
            days: vec![0, 4],
            at: AT,
        },
    ];
    whens.extend([1, 7, 45, 60, 90, 1440].map(When::Minutes));
    whens.extend([1, 28, 29, 30, 31].map(|day| When::Monthly { day, at: AT }));
    let cron = [
        "*/20 8-17 * * 1-5",
        "0 0 13 * 5",
        "5 4 * jan,jul *",
        "1,2 3 29 2 *",
        "0 12 * * 0",
    ];
    whens.extend(cron.map(|text| When::Cron(text.into())));
    whens
}
