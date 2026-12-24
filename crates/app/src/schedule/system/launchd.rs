//! Agents of launchd, one for each job, in `~/Library/LaunchAgents`. They run
//! while the user is signed in.
//!
//! launchd starts a job that was missed while the computer slept, but not one
//! that was missed while it was off, and it knows no last day of a month. So
//! it also starts jobs when the user signs in and on every day that could be
//! the last, and [`super::is_due`] decides.

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};

use otterbase_core::schedule::{Days, Times};
use uuid::Uuid;

use super::{
    Entry, Program, System,
    files::{delete, write, xml},
};

/// Never change it, or the jobs that are there run twice.
const PREFIX: &str = "app.otterbase.job.";
/// More moments than this are told more roughly.
const MOST: usize = 500;

pub struct Launchd {
    /// Where the agents are. `None` without a home folder.
    folder: Option<PathBuf>,
    launchctl: PathBuf,
    /// The user's number.
    user: Option<String>,
    program: Result<Program, String>,
}

impl Launchd {
    pub fn native() -> Self {
        let user = Command::new("/usr/bin/id").arg("-u").output().ok();
        let user = user.filter(|output| output.status.success());
        let user = user.map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
        Self {
            folder: std::env::home_dir().map(|home| home.join("Library/LaunchAgents")),
            launchctl: "/bin/launchctl".into(),
            user,
            program: Program::current(),
        }
    }

    fn folder(&self) -> Result<&Path, String> {
        let folder = self.folder.as_deref();
        folder.ok_or_else(|| "There is no home folder.".into())
    }

    fn path(&self, id: Uuid) -> Result<PathBuf, String> {
        Ok(self.folder()?.join(format!("{PREFIX}{id}.plist")))
    }

    /// The session of the user, as launchd names it.
    fn domain(&self) -> Result<String, String> {
        let user = self.user.as_ref();
        let user = user.ok_or("The number of the user can't be found.")?;
        Ok(format!("gui/{user}"))
    }

    fn call(&self, args: &[&str]) -> Result<(), String> {
        let output = Command::new(&self.launchctl).args(args).output();
        let output = output.map_err(|error| format!("launchctl can't be started: {error}."))?;
        if output.status.success() {
            return Ok(());
        }
        let error = String::from_utf8_lossy(&output.stderr);
        let error = error.trim().trim_end_matches('.');
        Err(format!("launchd refused it: {error}."))
    }

    fn is_loaded(&self, id: Uuid) -> bool {
        let Ok(domain) = self.domain() else {
            return false;
        };
        self.call(&["print", &format!("{domain}/{PREFIX}{id}")])
            .is_ok()
    }

    fn unload(&self, id: Uuid) -> Result<(), String> {
        match self.is_loaded(id) {
            true => self.call(&["bootout", &format!("{}/{PREFIX}{id}", self.domain()?)]),
            false => Ok(()),
        }
    }

    fn agent(&self, entry: &Entry) -> Result<String, String> {
        let program = self.program.as_ref().map_err(Clone::clone)?;
        let mut arguments = String::new();
        for argument in program.arguments(entry.id)? {
            let _ = writeln!(arguments, "\t\t<string>{}</string>", xml(&argument));
        }
        let mut moments = String::new();
        for moment in moments_of(&entry.when.times()?) {
            moments.push_str("\t\t<dict>\n");
            for (name, value) in moment {
                let _ = writeln!(
                    moments,
                    "\t\t\t<key>{name}</key>\n\t\t\t<integer>{value}</integer>"
                );
            }
            moments.push_str("\t\t</dict>\n");
        }
        Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             \t<key>Label</key>\n\t<string>{PREFIX}{}</string>\n\
             \t<key>ProgramArguments</key>\n\t<array>\n{arguments}\t</array>\n\
             \t<key>RunAtLoad</key>\n\t<{}/>\n\
             \t<key>StartCalendarInterval</key>\n\t<array>\n{moments}\t</array>\n\
             </dict>\n</plist>\n",
            entry.id, entry.catch_up,
        ))
    }
}

type Moment = Vec<(&'static str, u8)>;

/// Everything that is left out of a moment can have any value.
fn moments_of(times: &Times) -> Vec<Moment> {
    let mut clocks: Vec<Moment> = Vec::new();
    for (minutes, hours) in times.grouped() {
        let hours: Vec<Option<u8>> = match hours.len() {
            24 => vec![None],
            _ => hours.into_iter().map(Some).collect(),
        };
        let minutes: Vec<Option<u8>> = match minutes.len() {
            60 => vec![None],
            _ => minutes.into_iter().map(Some).collect(),
        };
        for hour in &hours {
            for minute in &minutes {
                let hour = hour.map(|hour| ("Hour", hour));
                clocks.push(
                    hour.into_iter()
                        .chain(minute.map(|m| ("Minute", m)))
                        .collect(),
                );
            }
        }
    }
    if clocks.len() > MOST {
        clocks = vec![Vec::new()];
    }
    // Here, the week starts on Sunday.
    let weekday = |day: u8| ("Weekday", (day + 1) % 7);
    let days: Vec<Moment> = match &times.days {
        Days::Every => vec![Vec::new()],
        Days::Week(days) => (0..7)
            .filter(|day| days[usize::from(*day)])
            .map(|day| vec![weekday(day)])
            .collect(),
        Days::Month(day @ 29..) => (28..=*day).map(|day| vec![("Day", day)]).collect(),
        Days::Month(day) => vec![vec![("Day", *day)]],
        Days::Cron(cron) => {
            let by_month = cron.month_days.iter().flatten();
            let by_week = cron.week_days.iter().flatten();
            // Either is enough, so each has moments of its own.
            let mut days: Vec<Moment> = by_month.map(|day| vec![("Day", *day)]).collect();
            days.extend(by_week.map(|day| vec![weekday(*day)]));
            if days.is_empty() {
                days.push(Vec::new());
            }
            match &cron.months {
                None => days,
                Some(months) => months
                    .iter()
                    .flat_map(|month| {
                        let with_month = |day: &Moment| [&[("Month", *month)], &day[..]].concat();
                        days.iter().map(with_month).collect::<Vec<_>>()
                    })
                    .collect(),
            }
        }
    };
    if clocks.len() * days.len() > MOST {
        return clocks;
    }
    let all = days
        .iter()
        .flat_map(|day| clocks.iter().map(|clock| [&day[..], &clock[..]].concat()));
    all.collect()
}

impl System for Launchd {
    fn problem(&self) -> Option<String> {
        if !self.launchctl.exists() {
            return Some(
                "launchd wasn't found, so jobs can't start by themselves. You can still run them \
                 by hand."
                    .into(),
            );
        }
        let path = &self.program.as_ref().ok()?.path;
        // An app that was opened right after the download runs from a place
        // that is gone later, and a disk image is not always there.
        let is_passing = path
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation")
            || path.starts_with("/Volumes");
        is_passing.then(|| {
            "Jobs can't start by themselves from here. Move Otterbase to the folder \
             “Applications” and open it again."
                .into()
        })
    }

    fn hint(&self) -> Option<String> {
        Some("Jobs run while you are signed in.".into())
    }

    fn install(&self, entry: &Entry) -> Result<(), String> {
        let (folder, path) = (self.folder()?, self.path(entry.id)?);
        let agent = self.agent(entry)?;
        fs::create_dir_all(folder)
            .map_err(|error| format!("{} can't be made: {error}.", folder.display()))?;
        let is_new = write(&path, agent.as_bytes())?;
        if !is_new && self.is_loaded(entry.id) {
            return Ok(());
        }
        let set_up = || {
            self.unload(entry.id)?;
            let path = path.display().to_string();
            self.call(&["bootstrap", &self.domain()?, &path])
        };
        set_up().inspect_err(|_| {
            // So that the next try doesn't take it for done.
            let _ = delete(&path);
        })
    }

    fn remove(&self, id: Uuid) -> Result<(), String> {
        // The file goes in any case. Without it, it is gone after the next
        // sign-in at the latest.
        let unloaded = self.unload(id);
        delete(&self.path(id)?)?;
        unloaded
    }

    fn installed(&self) -> Result<Vec<Uuid>, String> {
        let program = self.program.as_ref().map_err(Clone::clone)?;
        let entries = match fs::read_dir(self.folder()?) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("The agents can't be read: {error}.")),
        };
        let data = program.data_arguments()?;
        let data = data.map(|words| words.map(|word| format!("<string>{}</string>", xml(&word))));
        let is_ours = |id: &Uuid| {
            let agent = self.path(*id).ok();
            let agent = agent.and_then(|path| fs::read_to_string(path).ok());
            agent.is_some_and(|agent| match &data {
                Some(words) => words.iter().all(|word| agent.contains(word)),
                None => !agent.contains("<string>--data</string>"),
            })
        };
        let ids = entries.flatten().filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_prefix(PREFIX)?.strip_suffix(".plist")?;
            id.parse().ok()
        });
        Ok(ids.filter(is_ours).collect())
    }

    /// launchd doesn't tell, but the times are the same as ours.
    fn next_runs(&self) -> Result<HashMap<Uuid, SystemTime>, String> {
        Ok(HashMap::new())
    }

    fn told_at(&self, id: Uuid) -> Option<SystemTime> {
        fs::metadata(self.path(id).ok()?).ok()?.modified().ok()
    }
}

/// With the launchd of this computer, but jobs that never come.
#[cfg(all(test, target_os = "macos"))]
#[test]
fn launchd_takes_the_agents() {
    if std::env::var_os("OTTERBASE_TEST_JOBS").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_JOBS is not set");
        return;
    }
    let system = Launchd::native();
    for when in super::test_whens() {
        let entry = Entry {
            id: Uuid::new_v4(),
            when,
            catch_up: false,
        };
        system.install(&entry).unwrap();
        assert!(system.is_loaded(entry.id));
        let mut lint = Command::new("/usr/bin/plutil");
        lint.arg("-lint").arg(system.path(entry.id).unwrap());
        assert!(lint.output().unwrap().status.success());
        assert!(system.installed().unwrap().contains(&entry.id));
        system.remove(entry.id).unwrap();
        assert!(!system.is_loaded(entry.id));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use otterbase_core::schedule::{Clock, When};

    use super::*;

    /// A launchctl that knows which agents are loaded.
    fn setup(folder: &Path) -> Launchd {
        let launchctl = folder.join("launchctl");
        let script = format!(
            "#!/bin/sh\ncd '{}'\necho \"$*\" >>calls\ncase $1 in\n\
             print) test -e \"loaded-${{2##*/}}\" ;;\n\
             bootout) rm \"loaded-${{2##*/}}\" ;;\n\
             bootstrap) name=${{3##*/}}; touch \"loaded-${{name%.plist}}\" ;;\nesac\n",
            folder.display()
        );
        fs::write(&launchctl, script).unwrap();
        fs::set_permissions(&launchctl, fs::Permissions::from_mode(0o755)).unwrap();
        Launchd {
            folder: Some(folder.join("agents")),
            launchctl,
            user: Some("501".into()),
            program: Ok(Program {
                path: "/Applications/A & <B>.app/otterbase".into(),
                data: None,
            }),
        }
    }

    fn calls(folder: &Path) -> Vec<String> {
        let calls = fs::read_to_string(folder.join("calls")).unwrap_or_default();
        let _ = fs::remove_file(folder.join("calls"));
        let words = calls.lines().map(|line| line.split(' ').next().unwrap());
        words.map(ToOwned::to_owned).collect()
    }

    fn entry(when: When) -> Entry {
        Entry {
            id: Uuid::new_v4(),
            when,
            catch_up: true,
        }
    }

    /// Every time of ours must start it, and the days must not be far more.
    #[test]
    fn no_time_is_left_out() {
        for when in super::super::test_whens() {
            let moments = moments_of(&when.times().unwrap());
            assert!(!moments.is_empty() && moments.len() <= MOST, "{when:?}");
            let mut now: jiff::ZonedDateTime = "2027-02-10T12:00[Europe/Berlin]".parse().unwrap();
            for _ in 0..200 {
                now = when.next(&now).unwrap();
                let fits = |moment: &Moment| {
                    moment.iter().all(|(name, value)| {
                        let value = i64::from(*value);
                        value
                            == match *name {
                                "Minute" => i64::from(now.minute()),
                                "Hour" => i64::from(now.hour()),
                                "Day" => i64::from(now.day()),
                                "Month" => i64::from(now.month()),
                                _ => i64::from(now.weekday().to_sunday_zero_offset()),
                            }
                    })
                };
                assert!(moments.iter().any(fits), "{when:?} at {now}");
            }
        }
        let at = Clock::new(3, 5);
        let daily = moments_of(&When::Daily { at }.times().unwrap());
        assert_eq!(daily, [[("Hour", 3), ("Minute", 5)]]);
        assert_eq!(
            moments_of(&When::Minutes(1).times().unwrap()),
            [Moment::new()]
        );
    }

    #[test]
    fn tells_launchd_only_what_is_new() {
        let folder = tempfile::tempdir().unwrap();
        let mut launchd = setup(folder.path());
        let mut entry = entry(When::Minutes(5));
        launchd.install(&entry).unwrap();
        assert_eq!(calls(folder.path()), ["print", "bootstrap"]);
        assert!(launchd.told_at(entry.id).is_some());
        launchd.install(&entry).unwrap();
        assert_eq!(calls(folder.path()), ["print"]);
        entry.when = When::Minutes(6);
        launchd.install(&entry).unwrap();
        assert_eq!(calls(folder.path()), ["print", "bootout", "bootstrap"]);

        assert_eq!(launchd.installed().unwrap(), [entry.id]);
        // Those of another data folder are none of our business.
        launchd.program.as_mut().unwrap().data = Some("/elsewhere".into());
        assert!(launchd.installed().unwrap().is_empty());
        launchd.program.as_mut().unwrap().data = None;
        launchd.remove(entry.id).unwrap();
        assert!(launchd.installed().unwrap().is_empty());
        assert!(!launchd.is_loaded(entry.id));
    }

    #[test]
    fn the_files_are_valid() {
        let folder = tempfile::tempdir().unwrap();
        let mut launchd = setup(folder.path());
        launchd.program.as_mut().unwrap().data = Some("/a \"b\" & 'c'".into());
        for when in super::super::test_whens() {
            let agent = launchd.agent(&entry(when)).unwrap();
            assert!(
                agent.contains("<string>/Applications/A &amp; &lt;B&gt;.app/otterbase</string>")
            );
            assert_eq!(
                agent.matches("<dict>").count(),
                agent.matches("</dict>").count()
            );
        }
    }

    #[test]
    fn a_place_that_is_gone_later_will_not_do() {
        let folder = tempfile::tempdir().unwrap();
        let mut launchd = setup(folder.path());
        assert_eq!(launchd.problem(), None);
        for path in [
            "/private/var/folders/x/AppTranslocation/Y/d/Otterbase.app/Contents/MacOS/otterbase",
            "/Volumes/Otterbase/Otterbase.app/Contents/MacOS/otterbase",
        ] {
            launchd.program.as_mut().unwrap().path = path.into();
            assert!(launchd.problem().unwrap().contains("Applications"));
        }
    }
}
