//! Timers of the user's own systemd. Each job is a service and a timer in
//! `~/.config/systemd/user`, named after its number.

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use otterbase_core::schedule::{Days, Times};
use uuid::Uuid;

use super::{Entry, Program, System};

const PREFIX: &str = "otterbase-job-";
const WEEK: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

pub struct Systemd {
    /// Where the units are. `None` without a home folder.
    folder: Option<PathBuf>,
    systemctl: PathBuf,
    program: Result<Program, String>,
    /// Has a file for each user whose services also run without a session.
    linger: PathBuf,
}

impl Systemd {
    pub fn native() -> Self {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let config = config.filter(|path| path.is_absolute());
        let config = config.or_else(|| Some(std::env::home_dir()?.join(".config")));
        Self {
            folder: config.map(|config| config.join("systemd/user")),
            systemctl: "systemctl".into(),
            program: Program::current(),
            linger: "/var/lib/systemd/linger".into(),
        }
    }

    fn folder(&self) -> Result<&Path, String> {
        let folder = self.folder.as_deref();
        folder.ok_or_else(|| "There is no home folder.".into())
    }

    fn path(&self, id: Uuid, kind: &str) -> Result<PathBuf, String> {
        Ok(self.folder()?.join(format!("{PREFIX}{id}.{kind}")))
    }

    fn call(&self, args: &[&str]) -> Result<String, String> {
        let mut command = Command::new(&self.systemctl);
        let output = command.arg("--user").args(args).output();
        let output = output.map_err(|error| format!("systemctl can't be started: {error}."))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let error = String::from_utf8_lossy(&output.stderr);
        let error = error.trim().trim_end_matches('.');
        Err(format!("systemd refused it: {error}."))
    }

    /// The line that tells our jobs from those of another data folder.
    fn data_line(program: &Program) -> Result<Option<String>, String> {
        let Some(data) = &program.data else {
            return Ok(None);
        };
        let value = quoted(&format!("OTTERBASE_DATA_DIR={}", text(data)?));
        Ok(Some(format!("Environment={value}\n")))
    }

    fn service(&self, id: Uuid) -> Result<String, String> {
        let program = self.program.as_ref().map_err(Clone::clone)?;
        let mut unit =
            String::from("[Unit]\nDescription=Scheduled job of Otterbase\n\n[Service]\n");
        unit.push_str("Type=oneshot\n");
        unit.push_str(&Self::data_line(program)?.unwrap_or_default());
        let path = text(&program.path)?;
        if path.contains(['"', '\'', '\\']) {
            // Not even if they are quoted.
            return Err(format!(
                "systemd can't start a program with quotes or backslashes in its path: {path}"
            ));
        }
        let path = quoted(path);
        let _ = writeln!(unit, "ExecStart={path} schedule run {id} --by-timer");
        // Something was left out, or it was running already. The page tells.
        unit.push_str("SuccessExitStatus=8 10\n");
        Ok(unit)
    }
}

fn text(path: &Path) -> Result<&str, String> {
    let text = path
        .to_str()
        .filter(|text| !text.contains(char::is_control));
    text.ok_or_else(|| format!("systemd can't use this path: {}", path.display()))
}

/// Quotes a word so that systemd takes it as it is.
fn quoted(text: &str) -> String {
    let text = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{}\"", text.replace('%', "%%"))
}

fn timer(entry: &Entry) -> Result<String, String> {
    let mut unit = String::from("[Unit]\nDescription=Scheduled job of Otterbase\n\n[Timer]\n");
    for line in calendar(&entry.when.times()?) {
        let _ = writeln!(unit, "OnCalendar={line}");
    }
    let _ = writeln!(unit, "Persistent={}", entry.catch_up);
    unit.push_str("AccuracySec=1s\n\n[Install]\nWantedBy=timers.target\n");
    Ok(unit)
}

/// The times as systemd writes them.
fn calendar(times: &Times) -> Vec<String> {
    let list = |values: &[u8]| {
        let values: Vec<_> = values.iter().map(|value| format!("{value:02}")).collect();
        values.join(",")
    };
    let week = |days: &mut dyn Iterator<Item = usize>| {
        let names: Vec<_> = days.map(|day| WEEK[day]).collect();
        format!("{} ", names.join(","))
    };
    let days = match &times.days {
        Days::Every => vec!["*-*-*".to_owned()],
        Days::Week(days) => {
            let mut chosen = (0..7).filter(|day| days[*day]);
            vec![format!("{}*-*-*", week(&mut chosen))]
        }
        // `~01` is the last day of a month.
        Days::Month(31) => vec!["*-*~01".to_owned()],
        Days::Month(day @ 29..) => vec![format!("*-*-{day}"), "*-02~01".to_owned()],
        Days::Month(day) => vec![format!("*-*-{day:02}")],
        Days::Cron(cron) => {
            let months = cron.months.as_deref().map_or("*".into(), list);
            let by_month = cron.month_days.as_deref();
            let by_month = by_month.map(|days| format!("*-{months}-{}", list(days)));
            let by_week = cron.week_days.as_deref().map(|days| {
                let mut days = days.iter().map(|day| *day as usize);
                format!("{}*-{months}-*", week(&mut days))
            });
            // Either is enough, and so are two lines.
            let both: Vec<_> = by_month.into_iter().chain(by_week).collect();
            match both.is_empty() {
                true => vec![format!("*-{months}-*")],
                false => both,
            }
        }
    };
    let mut lines = Vec::new();
    for (minutes, hours) in times.grouped() {
        let part = |values: &[u8], all| match values.len() == all {
            true => "*".to_owned(),
            false => list(values),
        };
        let clock = format!("{}:{}:00", part(&hours, 24), part(&minutes, 60));
        lines.extend(days.iter().map(|day| format!("{day} {clock}")));
    }
    lines
}

/// Whether the file had something else in it.
fn write(path: &Path, content: &str) -> Result<bool, String> {
    if fs::read_to_string(path).is_ok_and(|found| found == content) {
        return Ok(false);
    }
    let failed = |error: io::Error| format!("{} can't be written: {error}.", path.display());
    // systemd never sees half of it.
    let part = path.with_extension("otterbase-part");
    fs::write(&part, content).map_err(failed)?;
    fs::rename(&part, path).map_err(failed)?;
    Ok(true)
}

fn delete(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(format!("{} can't be deleted: {error}.", path.display()))
        }
        _ => Ok(()),
    }
}

impl System for Systemd {
    fn problem(&self) -> Option<String> {
        let nothing = "systemd isn't running here, so jobs can't start by themselves. You can \
                       still run them by hand.";
        // It exits with an error for a system that is only degraded.
        let mut command = Command::new(&self.systemctl);
        let output = command.args(["--user", "is-system-running"]).output();
        let state = output.map(|output| output.stdout).unwrap_or_default();
        match String::from_utf8_lossy(&state).trim() {
            "" | "offline" | "unknown" => Some(nothing.into()),
            _ => None,
        }
    }

    fn hint(&self) -> Option<String> {
        let user = std::env::var("USER").ok().filter(|user| !user.is_empty())?;
        (!self.linger.join(user).exists()).then(|| {
            "Jobs run while you are signed in. To run them without that, use this command once: \
             loginctl enable-linger"
                .into()
        })
    }

    fn install(&self, entry: &Entry) -> Result<(), String> {
        let folder = self.folder()?;
        let (service, timer_text) = (self.service(entry.id)?, timer(entry)?);
        fs::create_dir_all(folder)
            .map_err(|error| format!("{} can't be made: {error}.", folder.display()))?;
        let has_moved = write(&self.path(entry.id, "service")?, &service)?;
        let path = self.path(entry.id, "timer")?;
        let has_new_times = write(&path, &timer_text)?;
        if !has_moved && !has_new_times {
            return Ok(());
        }
        let name = format!("{PREFIX}{}.timer", entry.id);
        let set_up = || {
            self.call(&["daemon-reload"])?;
            if has_new_times {
                self.call(&["stop", &name])?;
                // Else it would make up for a time that wasn't there before.
                // There is nothing to clean the first time.
                let _ = self.call(&["clean", "--what=state", &name]);
            }
            self.call(&["enable", "--now", &name]).map(drop)
        };
        set_up().inspect_err(|_| {
            // So that the next try doesn't take it for done.
            let _ = delete(&path);
        })
    }

    fn remove(&self, id: Uuid) -> Result<(), String> {
        let name = format!("{PREFIX}{id}.timer");
        // The files go in any case. Without them nothing starts any more.
        let disabled = self.call(&["disable", "--now", &name]);
        let _ = self.call(&["clean", "--what=state", &name]);
        delete(&self.path(id, "timer")?)?;
        delete(&self.path(id, "service")?)?;
        self.call(&["daemon-reload"])?;
        disabled.map(drop)
    }

    fn installed(&self) -> Result<Vec<Uuid>, String> {
        let program = self.program.as_ref().map_err(Clone::clone)?;
        let data = Self::data_line(program)?;
        let entries = match fs::read_dir(self.folder()?) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("The timers can't be read: {error}.")),
        };
        let is_ours = |id: &Uuid| {
            let service = self.path(*id, "service").ok();
            let service = service.and_then(|path| fs::read_to_string(path).ok());
            service.is_some_and(|service| {
                let mut lines = service.split_inclusive('\n');
                let found = lines.find(|line| line.starts_with("Environment="));
                found == data.as_deref()
            })
        };
        let ids = entries.flatten().filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_prefix(PREFIX)?.strip_suffix(".service")?;
            id.parse().ok()
        });
        Ok(ids.filter(is_ours).collect())
    }

    fn next_runs(&self) -> Result<HashMap<Uuid, SystemTime>, String> {
        let pattern = format!("{PREFIX}*.timer");
        let list = self.call(&["list-timers", "--all", "--output=json", &pattern])?;
        let list: Vec<serde_json::Value> = serde_json::from_str(&list)
            .map_err(|error| format!("systemd's list of timers can't be read: {error}."))?;
        let next = list.iter().filter_map(|timer| {
            let name = timer["unit"].as_str()?;
            let id = name.strip_prefix(PREFIX)?.strip_suffix(".timer")?;
            let next = timer["next"].as_u64().filter(|next| *next > 0)?;
            Some((id.parse().ok()?, UNIX_EPOCH + Duration::from_micros(next)))
        });
        Ok(next.collect())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use otterbase_core::schedule::{Clock, When};

    use super::*;

    const AT: Clock = Clock::new(3, 5);

    fn whens() -> Vec<When> {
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

    /// A systemctl that only takes down what it is told.
    fn setup(folder: &Path) -> Systemd {
        let systemctl = folder.join("systemctl");
        let script = format!("#!/bin/sh\necho \"$*\" >>'{}/calls'\n", folder.display());
        fs::write(&systemctl, script).unwrap();
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755)).unwrap();
        Systemd {
            folder: Some(folder.join("units")),
            systemctl,
            program: Ok(Program {
                path: "/bin/true".into(),
                data: None,
            }),
            linger: folder.into(),
        }
    }

    fn calls(folder: &Path) -> Vec<String> {
        let calls = fs::read_to_string(folder.join("calls")).unwrap_or_default();
        let _ = fs::remove_file(folder.join("calls"));
        calls.lines().map(ToOwned::to_owned).collect()
    }

    fn entry(when: When) -> Entry {
        Entry {
            id: Uuid::new_v4(),
            when,
            catch_up: true,
        }
    }

    #[test]
    fn writes_the_times_of_systemd() {
        let lines = |when: When| calendar(&when.times().unwrap());
        assert_eq!(lines(When::Minutes(1)), ["*-*-* *:*:00"]);
        assert_eq!(lines(When::Minutes(30)), ["*-*-* *:00,30:00"]);
        let monthly = |day| When::Monthly { day, at: AT };
        assert_eq!(lines(monthly(31)), ["*-*~01 03:05:00"]);
        assert_eq!(lines(monthly(30)), ["*-*-30 03:05:00", "*-02~01 03:05:00"]);
        let either = When::Cron("0 0 13 * 5".into());
        assert_eq!(lines(either), ["*-*-13 00:00:00", "Fri *-*-* 00:00:00"]);
    }

    /// The page shows our own idea of the next run, so both must agree.
    #[test]
    fn systemd_reads_the_times_as_we_do() {
        if Command::new("systemd-analyze")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("SKIPPED: there is no systemd-analyze");
            return;
        }
        let zone = jiff::tz::TimeZone::get("Europe/Berlin").unwrap();
        for when in whens() {
            for base in ["2027-02-10T12:00", "2027-03-27T12:00", "2027-10-30T12:00"] {
                let base: jiff::civil::DateTime = base.parse().unwrap();
                let mut now = base.to_zoned_datetime(zone.clone()).unwrap();
                let ours: Vec<_> = (0..4)
                    .map(|_| {
                        now = when.next(&now).unwrap();
                        now.strftime("%Y-%m-%d %H:%M:%S").to_string()
                    })
                    .collect();
                let mut theirs = Vec::new();
                for line in calendar(&when.times().unwrap()) {
                    let output = Command::new("systemd-analyze")
                        .env("TZ", "Europe/Berlin")
                        .env("LC_ALL", "C")
                        .args(["calendar", "--iterations=4"])
                        .arg(format!(
                            "--base-time={}",
                            base.strftime("%Y-%m-%d %H:%M:%S")
                        ))
                        .arg(&line)
                        .output()
                        .unwrap();
                    assert!(output.status.success(), "{line}");
                    for found in String::from_utf8_lossy(&output.stdout).lines() {
                        let Some((name, time)) = found.split_once(": ") else {
                            continue;
                        };
                        if name.contains("Next elapse") || name.contains("Iteration") {
                            let words: Vec<_> = time.split_whitespace().collect();
                            theirs.push(format!("{} {}", words[1], words[2]));
                        }
                    }
                }
                theirs.sort();
                theirs.dedup();
                theirs.truncate(4);
                assert_eq!(ours, theirs, "{when:?} from {base}");
            }
        }
    }

    #[test]
    fn systemd_accepts_the_units() {
        if Command::new("systemd-analyze")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("SKIPPED: there is no systemd-analyze");
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        // Everything that means something to systemd.
        let strange = folder.path().join("a \"b\" %h $HOME \\n 'c'");
        fs::create_dir(&strange).unwrap();
        let plain = folder.path().join("a %h $HOME (b)");
        fs::create_dir(&plain).unwrap();
        let program = plain.join("otterbase");
        fs::copy("/bin/true", &program).unwrap();
        let mut systemd = setup(folder.path());
        systemd.program = Ok(Program {
            path: program,
            data: Some(strange),
        });
        for when in whens() {
            let entry = entry(when);
            systemd.install(&entry).unwrap();
            for kind in ["service", "timer"] {
                let output = Command::new("systemd-analyze")
                    .args(["verify", "--user", "--man=no"])
                    .arg(systemd.path(entry.id, kind).unwrap())
                    .output()
                    .unwrap();
                let error = String::from_utf8_lossy(&output.stderr);
                assert!(
                    output.status.success() && !error.contains(PREFIX),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn tells_systemd_only_what_is_new() {
        let folder = tempfile::tempdir().unwrap();
        let mut systemd = setup(folder.path());
        let mut entry = entry(When::Minutes(5));
        let name = format!("{PREFIX}{}.timer", entry.id);
        systemd.install(&entry).unwrap();
        let enable = format!("--user enable --now {name}");
        let clean = format!("--user clean --what=state {name}");
        let calls = || calls(folder.path());
        let first = calls();
        assert!(
            first.contains(&enable) && first.contains(&clean),
            "{first:?}"
        );
        systemd.install(&entry).unwrap();
        assert_eq!(calls(), [""; 0]);

        // A program that moved must not make it forget what it missed.
        systemd.program.as_mut().unwrap().path = "/bin/false".into();
        systemd.install(&entry).unwrap();
        assert_eq!(calls(), ["--user daemon-reload".to_owned(), enable]);
        entry.when = When::Minutes(6);
        systemd.install(&entry).unwrap();
        assert!(calls().contains(&clean));

        assert_eq!(systemd.installed().unwrap(), [entry.id]);
        // Those of another data folder are none of our business.
        systemd.program.as_mut().unwrap().data = Some("/elsewhere".into());
        assert!(systemd.installed().unwrap().is_empty());
        systemd.program.as_mut().unwrap().data = None;
        systemd.remove(entry.id).unwrap();
        assert!(systemd.installed().unwrap().is_empty());
        assert_eq!(
            fs::read_dir(folder.path().join("units")).unwrap().count(),
            0
        );
    }

    #[test]
    fn refuses_paths_that_systemd_does_not_take() {
        let folder = tempfile::tempdir().unwrap();
        let mut systemd = setup(folder.path());
        systemd.program.as_mut().unwrap().path = "/a \"b\"/otterbase".into();
        let error = systemd.install(&entry(When::Minutes(5))).unwrap_err();
        assert!(error.contains("quotes"), "{error}");
        assert!(calls(folder.path()).is_empty());
    }

    #[test]
    fn says_so_without_systemd() {
        let folder = tempfile::tempdir().unwrap();
        let mut systemd = setup(folder.path());
        systemd.systemctl = folder.path().join("missing");
        assert!(systemd.problem().unwrap().contains("isn't running"));
        let entry = entry(When::Minutes(5));
        assert!(systemd.install(&entry).is_err());
        // It isn't taken for done the next time.
        assert!(systemd.install(&entry).is_err());
    }
}
