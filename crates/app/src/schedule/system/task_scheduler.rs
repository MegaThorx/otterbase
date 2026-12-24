//! Tasks of the Windows Task Scheduler, one for each job. They run while the
//! user is signed in, without any rights that the user doesn't have.
//!
//! A task has at most 48 triggers. Jobs with more times than that start at a
//! steady pace, and [`super::is_due`] decides.

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs, io,
    path::PathBuf,
    process::{Command, Stdio},
    time::SystemTime,
};

use otterbase_core::schedule::{Clock, Days, Times};
use uuid::Uuid;

use super::{
    Entry, Program, System,
    files::{delete, write, xml},
};

/// Never change it, or the jobs that are there run twice.
const PREFIX: &str = "Otterbase job ";
/// The Task Scheduler takes no more.
const MOST: usize = 48;
const DAY: u32 = 24 * 60;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEK: [&str; 7] = otterbase_core::schedule::DAYS;

pub struct TaskScheduler {
    /// Where our copies of the tasks are, to see what has changed. Each data
    /// folder has its own.
    folder: Option<PathBuf>,
    schtasks: PathBuf,
    program: Result<Program, String>,
}

impl TaskScheduler {
    pub fn native(data: Option<PathBuf>) -> Self {
        let system = std::env::var_os("SystemRoot").map(PathBuf::from);
        let schtasks = system.map(|system| system.join("System32").join("schtasks.exe"));
        Self {
            folder: data.map(|data| data.join("jobs")),
            schtasks: schtasks.unwrap_or_else(|| "schtasks.exe".into()),
            program: Program::current(),
        }
    }

    fn folder(&self) -> Result<&PathBuf, String> {
        let folder = self.folder.as_ref();
        folder.ok_or_else(|| "There is no home folder.".into())
    }

    fn path(&self, id: Uuid) -> Result<PathBuf, String> {
        Ok(self.folder()?.join(format!("{id}.xml")))
    }

    fn call(&self, args: &[&str]) -> Result<(), String> {
        let mut command = Command::new(&self.schtasks);
        command.args(args).stdin(Stdio::null());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        }
        let output = command.output();
        let output = output.map_err(|error| format!("schtasks can't be started: {error}."))?;
        if output.status.success() {
            return Ok(());
        }
        let error = String::from_utf8_lossy(&output.stderr);
        let error = error.trim().trim_start_matches("ERROR: ");
        Err(format!(
            "The Task Scheduler refused it: {}.",
            error.trim_end_matches('.')
        ))
    }

    fn is_there(&self, id: Uuid) -> bool {
        self.call(&["/query", "/tn", &format!("{PREFIX}{id}")])
            .is_ok()
    }

    fn task(&self, entry: &Entry) -> Result<String, String> {
        let program = self.program.as_ref().map_err(Clone::clone)?;
        let arguments = program.arguments(entry.id)?;
        let words: Vec<_> = arguments[1..].iter().map(|word| quoted(word)).collect();
        Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
             <Task version=\"1.2\" \
             xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
             <RegistrationInfo>\n<Description>Scheduled job of Otterbase</Description>\n\
             </RegistrationInfo>\n\
             <Triggers>\n{}</Triggers>\n\
             <Principals>\n<Principal id=\"Author\">\n\
             <LogonType>InteractiveToken</LogonType>\n<RunLevel>LeastPrivilege</RunLevel>\n\
             </Principal>\n</Principals>\n\
             <Settings>\n\
             <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>\n\
             <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
             <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
             <StartWhenAvailable>{}</StartWhenAvailable>\n\
             <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n\
             </Settings>\n\
             <Actions Context=\"Author\">\n<Exec>\n\
             <Command>{}</Command>\n<Arguments>{}</Arguments>\n\
             </Exec>\n</Actions>\n</Task>\n",
            triggers(&entry.when.times()?),
            entry.catch_up,
            xml(&arguments[0]),
            xml(&words.join(" ")),
        ))
    }
}

/// A word as Windows programs take the line apart again.
fn quoted(word: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "-_.:\\/".contains(c);
    if !word.is_empty() && word.chars().all(is_plain) {
        return word.to_owned();
    }
    let mut text = String::from("\"");
    let mut slashes = 0;
    for c in word.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                text.push_str(&"\\".repeat(slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        text.push(c);
    }
    // Else they would quote the quote.
    text.push_str(&"\\".repeat(slashes));
    text.push('"');
    text
}

/// When a task starts on one of its days, in minutes from midnight: once, or
/// again and again.
#[derive(Debug, PartialEq, Eq)]
struct Start {
    at: u32,
    /// How many minutes lie between, and for how long.
    again: Option<(u32, u32)>,
}

fn starts(at: &[Clock]) -> Vec<Start> {
    let minutes: Vec<u32> = at
        .iter()
        .map(|clock| u32::from(clock.hour) * 60 + u32::from(clock.minute))
        .collect();
    let (Some(first), Some(last)) = (minutes.first(), minutes.last()) else {
        return Vec::new();
    };
    let steps: Vec<_> = minutes.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let is_even = steps.windows(2).all(|pair| pair[0] == pair[1]);
    if minutes.len() < 3 || (!is_even && minutes.len() <= MOST) {
        let start = |at: &u32| Start {
            at: *at,
            again: None,
        };
        return minutes.iter().map(start).collect();
    }
    let step = steps.iter().copied().fold(0, common_part);
    // The last one still counts.
    let long = (last - first + 1).min(DAY);
    vec![Start {
        at: *first,
        again: Some((step, long)),
    }]
}

/// The greatest number that both can be divided by.
fn common_part(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { common_part(b, a % b) }
}

fn triggers(times: &Times) -> String {
    let names = |days: &mut dyn Iterator<Item = usize>| {
        let days: String = days.map(|day| format!("<{} />", WEEK[day])).collect();
        format!(
            "<ScheduleByWeek>\n<WeeksInterval>1</WeeksInterval>\n\
             <DaysOfWeek>{days}</DaysOfWeek>\n</ScheduleByWeek>"
        )
    };
    let month = |days: &str, months: Option<&[u8]>| {
        let is_in = |month: &usize| months.is_none_or(|all| all.contains(&(*month as u8 + 1)));
        let months: String = (0..12)
            .filter(is_in)
            .map(|month| format!("<{} />", MONTHS[month]))
            .collect();
        format!(
            "<ScheduleByMonth>\n<DaysOfMonth>{days}</DaysOfMonth>\n<Months>{months}</Months>\n\
             </ScheduleByMonth>"
        )
    };
    let day = |day: &u8| format!("<Day>{day}</Day>");
    let every = || "<ScheduleByDay>\n<DaysInterval>1</DaysInterval>\n</ScheduleByDay>".to_owned();
    let mut days = match &times.days {
        Days::Every => vec![every()],
        Days::Week(days) => vec![names(&mut (0..7).filter(|day| days[*day]))],
        Days::Month(31) => vec![month("<Day>Last</Day>", None)],
        // In February it is the last one, whichever that is.
        Days::Month(wanted @ 29..) => {
            let others = [1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
            vec![
                month(&day(wanted), Some(&others)),
                month("<Day>Last</Day>", Some(&[2])),
            ]
        }
        Days::Month(wanted) => vec![month(&day(wanted), None)],
        Days::Cron(cron) => {
            let months = cron.months.as_deref();
            let by_month = cron.month_days.as_ref();
            let by_month = by_month.map(|days| days.iter().map(day).collect::<String>());
            let by_month = by_month.map(|days| month(&days, months));
            // A week knows no months, so those are looked at later.
            let by_week = cron.week_days.as_ref();
            let by_week = by_week.map(|days| names(&mut days.iter().map(|day| *day as usize)));
            let both: Vec<_> = by_month.into_iter().chain(by_week).collect();
            match both.is_empty() {
                true => {
                    let all: String = (1..=31).map(|number| day(&number)).collect();
                    vec![month(&all, months)]
                }
                false => both,
            }
        }
    };
    let starts = starts(&times.at);
    if starts.len() * days.len() > MOST {
        // Each of them on its own is fewer.
        days = vec![every()];
    }
    let mut out = String::new();
    for day in &days {
        for start in &starts {
            out.push_str("<CalendarTrigger>\n");
            if let Some((step, long)) = start.again {
                let _ = writeln!(
                    out,
                    "<Repetition>\n<Interval>PT{step}M</Interval>\n\
                     <Duration>PT{long}M</Duration>\n</Repetition>"
                );
            }
            // Long ago, and without a zone, so that it is the time on the clock.
            let (hour, minute) = (start.at / 60, start.at % 60);
            let _ = writeln!(
                out,
                "<StartBoundary>2024-01-01T{hour:02}:{minute:02}:00</StartBoundary>\n{day}\n\
                 </CalendarTrigger>"
            );
        }
    }
    out
}

/// What `schtasks` expects.
fn utf16(text: &str) -> Vec<u8> {
    let units = [0xfeff].into_iter().chain(text.encode_utf16());
    units.flat_map(u16::to_le_bytes).collect()
}

impl System for TaskScheduler {
    fn problem(&self) -> Option<String> {
        (!self.schtasks.exists()).then(|| {
            "The Task Scheduler wasn't found, so jobs can't start by themselves. You can still \
             run them by hand."
                .into()
        })
    }

    fn hint(&self) -> Option<String> {
        Some("Jobs run while you are signed in.".into())
    }

    fn install(&self, entry: &Entry) -> Result<(), String> {
        let (folder, path) = (self.folder()?, self.path(entry.id)?);
        let task = utf16(&self.task(entry)?);
        fs::create_dir_all(folder)
            .map_err(|error| format!("{} can't be made: {error}.", folder.display()))?;
        if !write(&path, &task)? && self.is_there(entry.id) {
            return Ok(());
        }
        let name = format!("{PREFIX}{}", entry.id);
        let file = path.display().to_string();
        self.call(&["/create", "/f", "/tn", &name, "/xml", &file])
            .inspect_err(|_| {
                // So that the next try doesn't take it for done.
                let _ = delete(&path);
            })
    }

    fn remove(&self, id: Uuid) -> Result<(), String> {
        if self.is_there(id) {
            // Our copy stays if this fails, so that it is tried again.
            self.call(&["/delete", "/f", "/tn", &format!("{PREFIX}{id}")])?;
        }
        delete(&self.path(id)?)
    }

    fn installed(&self) -> Result<Vec<Uuid>, String> {
        let entries = match fs::read_dir(self.folder()?) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("The tasks can't be read: {error}.")),
        };
        let ids = entries.flatten().filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.strip_suffix(".xml")?.parse().ok()
        });
        Ok(ids.collect())
    }

    /// It would tell in the language of the user. The times are the same as
    /// ours.
    fn next_runs(&self) -> Result<HashMap<Uuid, SystemTime>, String> {
        Ok(HashMap::new())
    }

    fn told_at(&self, id: Uuid) -> Option<SystemTime> {
        fs::metadata(self.path(id).ok()?).ok()?.modified().ok()
    }
}

/// With the Task Scheduler of this computer, but jobs that are gone at once.
#[cfg(all(test, windows))]
#[test]
fn the_task_scheduler_takes_the_tasks() {
    if std::env::var_os("OTTERBASE_TEST_JOBS").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_JOBS is not set");
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let system = TaskScheduler {
        folder: Some(folder.path().join("a ü")),
        ..TaskScheduler::native(None)
    };
    for when in super::test_whens() {
        let entry = Entry {
            id: Uuid::new_v4(),
            when,
            catch_up: false,
        };
        system.install(&entry).unwrap();
        assert!(system.is_there(entry.id), "{:?}", entry.when);
        system.remove(entry.id).unwrap();
        // Wine finds everything it is asked for.
        if std::env::var_os("OTTERBASE_TEST_WINE").is_none() {
            assert!(!system.is_there(entry.id));
        }
        // It can't be deleted twice.
        let name = format!("{PREFIX}{}", entry.id);
        assert!(system.call(&["/delete", "/f", "/tn", &name]).is_err());
    }
}

#[cfg(test)]
mod tests {
    use otterbase_core::schedule::When;

    use super::*;

    #[test]
    fn many_times_become_a_pace() {
        let starts = |when: When| starts(&when.times().unwrap().at);
        let again = |at, again| Start { at, again };
        assert_eq!(starts(When::Minutes(7)), [again(0, Some((7, 1436)))]);
        assert_eq!(starts(When::Minutes(1)), [again(0, Some((1, 1440)))]);
        assert_eq!(
            starts(When::Cron("*/20 8-17 * * *".into())),
            [again(480, Some((20, 581)))]
        );
        let twice = starts(When::Cron("5 3,4 * * *".into()));
        assert_eq!(twice, [again(185, None), again(245, None)]);
        // Too many, and not even: more often, and most of them for nothing.
        let uneven = starts(When::Cron("0,5,20 * * * *".into()));
        assert_eq!(uneven, [again(0, Some((5, 1401)))]);
    }

    #[test]
    fn days_are_named() {
        let of = |when: When| triggers(&when.times().unwrap());
        let at = Clock::new(3, 5);
        let last = of(When::Monthly { day: 31, at });
        assert!(last.contains("<Day>Last</Day>") && last.contains("T03:05:00<"));
        let thirtieth = of(When::Monthly { day: 30, at });
        assert_eq!(thirtieth.matches("<CalendarTrigger>").count(), 2);
        assert_eq!(thirtieth.matches("<February />").count(), 1);
        let either = of(When::Cron("0 0 13 jan 5".into()));
        assert!(either.contains("<Day>13</Day>") && either.contains("<Friday />"));
        for when in super::super::test_whens() {
            let count = of(when.clone()).matches("<CalendarTrigger>").count();
            assert!((1..=MOST).contains(&count), "{when:?}");
        }
    }

    #[test]
    fn words_stay_whole() {
        assert_eq!(quoted("--data"), "--data");
        assert_eq!(quoted(r"C:\Users\me"), r"C:\Users\me");
        assert_eq!(quoted(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(quoted(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quoted(""), "\"\"");
    }

    #[test]
    fn says_so_without_it() {
        let folder = tempfile::tempdir().unwrap();
        let system = TaskScheduler {
            folder: Some(folder.path().join("jobs")),
            schtasks: folder.path().join("missing"),
            program: Ok(Program {
                path: "otterbase.exe".into(),
                data: None,
            }),
        };
        assert!(system.problem().unwrap().contains("wasn't found"));
        let entry = Entry {
            id: Uuid::new_v4(),
            when: When::Minutes(5),
            catch_up: true,
        };
        assert!(system.install(&entry).is_err());
        assert!(system.installed().unwrap().is_empty());
    }
}
