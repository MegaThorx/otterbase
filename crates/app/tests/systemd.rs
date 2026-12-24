//! Real timers, in the container of `scripts/test-systemd up`. Nothing here
//! reaches the systemd of whoever runs the tests.
#![cfg(target_os = "linux")]

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};

use jiff::{ToSpan as _, ZonedDateTime};
use otterbase_core::{
    ConnectionProfile, Remember, parse_url,
    schedule::{Clock, Plan, Step, When},
    transfer::{ExportFormat, IfExists, Job, RunSql, Sql, Target},
};
use otterbase_store::{RunState, Schedule, ScheduleRun, Store};
use uuid::Uuid;

struct Setup {
    container: String,
    folder: PathBuf,
    store: Store,
    connection: ConnectionProfile,
}

impl Drop for Setup {
    fn drop(&mut self) {
        for job in self.store.schedules().list().recv_blocking().unwrap() {
            self.store
                .schedules()
                .delete(job.id)
                .recv_blocking()
                .unwrap();
        }
        let output = self.otterbase(&["schedule", "sync"]);
        if !std::thread::panicking() {
            assert!(output.status.success(), "{output:?}");
            assert_eq!(self.units(), "");
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn setup() -> Option<Setup> {
    let Ok(container) = std::env::var("OTTERBASE_TEST_SYSTEMD") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_SYSTEMD is not set");
        return None;
    };
    // It is at the same place in the container.
    let target = Path::new(env!("CARGO_BIN_EXE_otterbase")).parent().unwrap();
    let shared = target.parent().unwrap().join("test-systemd");
    let folder = shared.join(Uuid::new_v4().to_string());
    std::fs::create_dir_all(&folder).unwrap();
    let (store, opened) = Store::open(Some(folder.clone()));
    opened.recv_blocking().unwrap();
    // Nobody answers there, which is enough to see that a job ran.
    let url = "postgres://otter@127.0.0.1:1/a";
    let mut connection = ConnectionProfile::new(parse_url(url).unwrap().0);
    (connection.name, connection.remember) = ("Nobody".into(), Remember::Never);
    store
        .connections()
        .save(&connection)
        .recv_blocking()
        .unwrap();
    Some(Setup {
        container,
        folder,
        store,
        connection,
    })
}

impl Setup {
    fn inside(&self, args: &[&str]) -> Output {
        let user = String::from_utf8(Command::new("id").arg("-u").output().unwrap().stdout);
        let runtime = format!("XDG_RUNTIME_DIR=/run/user/{}", user.unwrap().trim());
        let data = format!("OTTERBASE_DATA_DIR={}", self.folder.display());
        let mut command = Command::new("docker");
        command.args(["exec", "-u", "otter", "-e", &runtime, "-e", &data]);
        command.arg(&self.container).args(args);
        command.output().unwrap()
    }

    fn otterbase(&self, args: &[&str]) -> Output {
        self.inside(&[&["/otterbase/otterbase"], args].concat())
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        let output = self.inside(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    #[track_caller]
    fn sync(&self) {
        self.ok(&["/otterbase/otterbase", "schedule", "sync"]);
    }

    /// The names of our units that systemd has files for.
    fn units(&self) -> String {
        let id = self.folder.display().to_string();
        let find = format!("grep -ls '{id}' ~/.config/systemd/user/* || true");
        self.ok(&["sh", "-c", &find])
    }

    fn save(&self, id: Uuid, when: When, catch_up: bool, is_paused: bool) {
        let schedule = Schedule {
            id,
            is_paused,
            plan: Plan {
                name: "Job".into(),
                when,
                catch_up,
                steps: vec![Step {
                    id: Uuid::new_v4(),
                    connection: self.connection.id,
                    connection_name: self.connection.name.clone(),
                    job: Job::RunSql(RunSql {
                        sql: Sql::Text("select 1".into()),
                        format: ExportFormat::Csv(Default::default()),
                        target: Target::Stdout,
                        if_exists: IfExists::Fail,
                        transaction: false,
                    }),
                    keep: None,
                    agreed: None,
                }],
                go_on: false,
                mail: None,
            },
        };
        self.store
            .schedules()
            .save(&schedule)
            .recv_blocking()
            .unwrap();
    }

    fn runs(&self, id: Uuid) -> Vec<ScheduleRun> {
        self.store.schedules().runs(id).recv_blocking().unwrap()
    }

    fn wait_for_run(&self, id: Uuid, within: Duration) -> ScheduleRun {
        let start = Instant::now();
        loop {
            let run = self.runs(id).into_iter().find(|run| run.ended.is_some());
            if let Some(run) = run {
                return run;
            }
            assert!(start.elapsed() < within, "it never ran");
            sleep(Duration::from_millis(200));
        }
    }
}

/// Every day, but some hours from now, so that it doesn't start meanwhile.
fn later(hours: i64) -> When {
    let time = ZonedDateTime::now().with_time_zone(jiff::tz::TimeZone::UTC);
    let time = time.checked_add(hours.hours()).unwrap();
    When::Daily {
        at: Clock::new(time.hour() as u8, time.minute() as u8),
    }
}

#[test]
fn a_timer_starts_a_job() {
    let Some(setup) = setup() else { return };
    let id = Uuid::new_v4();
    setup.save(id, When::Minutes(1), true, false);
    setup.sync();
    let list = setup.ok(&["/otterbase/otterbase", "schedule", "list", "--json"]);
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let left = list[0]["next"].as_u64().unwrap() as i64 - now.unwrap().as_secs() as i64;
    assert!((-1..=60).contains(&left), "{list}");

    let run = setup.wait_for_run(id, Duration::from_secs(75));
    assert_eq!(run.state, RunState::Failed);
    assert!(!run.by_hand && run.summary.contains("127.0.0.1"), "{run:?}");
    // systemd knows how it went as well.
    let unit = format!("otterbase-job-{id}.service");
    let show = ["systemctl", "--user", "show", "-p", "ExecMainStatus", &unit];
    assert_eq!(setup.ok(&show).trim(), "ExecMainStatus=3");

    setup.save(id, When::Minutes(1), true, true);
    setup.sync();
    assert_eq!(setup.units(), "");
}

/// The computer was off for three days.
fn miss(setup: &Setup, id: Uuid) {
    let name = format!("otterbase-job-{id}.timer");
    let script = format!(
        "systemctl --user stop {name} && mkdir -p ~/.local/share/systemd/timers && \
         touch -d '3 days ago' ~/.local/share/systemd/timers/stamp-{name}"
    );
    setup.ok(&["sh", "-c", &script]);
}

#[test]
fn makes_up_for_what_was_missed_if_wanted() {
    let Some(setup) = setup() else { return };
    let (missed, strict, changed) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    setup.save(missed, later(5), true, false);
    setup.save(strict, later(5), false, false);
    setup.save(changed, later(5), true, false);
    setup.sync();
    sleep(Duration::from_secs(2));
    // New jobs have missed nothing.
    for id in [missed, strict, changed] {
        assert!(setup.runs(id).is_empty());
        miss(&setup, id);
    }
    // One with new times has nothing to make up for either.
    setup.save(changed, later(7), true, false);
    setup.sync();
    for id in [missed, strict] {
        let name = format!("otterbase-job-{id}.timer");
        setup.ok(&["systemctl", "--user", "start", &name]);
    }
    setup.wait_for_run(missed, Duration::from_secs(20));
    sleep(Duration::from_secs(2));
    assert_eq!(setup.runs(missed).len(), 1);
    assert!(setup.runs(strict).is_empty() && setup.runs(changed).is_empty());
}
