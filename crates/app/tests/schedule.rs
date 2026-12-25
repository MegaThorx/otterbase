//! Scheduled jobs as the system runs them: without a display, a session bus,
//! or anybody who could answer a question.
#![cfg(unix)]

use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use otterbase_core::{
    ConnectionProfile, Environment, Remember,
    catalog::ObjectName,
    compare::{
        CompareSchemas, Copy, CopyTable, CopyTables, IfThere, Other, SchemaPair, SyncRows,
        TablePair, Then, Wanted,
    },
    mail::{MailSecurity, MailServer},
    parse_url,
    schedule::{Attach, Clock, MailRule, MailWhen, Plan, Step, When, fingerprint},
    transfer::{
        ColumnPlan, Export, ExportFormat, Generate, Generator, IfExists, Import, ImportMode, Job,
        Mapping, NewColumn, NewTable, RunSql, Source, Sql, Target, read,
    },
};
use otterbase_store::{RunState, Schedule, ScheduleRun, Store};
use tempfile::TempDir;
use uuid::Uuid;

struct Setup {
    folder: TempDir,
    store: Store,
    test: ConnectionProfile,
    live: ConnectionProfile,
}

fn setup() -> Option<Setup> {
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_URL is not set");
        return None;
    };
    let folder = tempfile::tempdir().unwrap();
    let (store, opened) = Store::open(Some(folder.path().join("data")));
    opened.recv_blocking().unwrap();
    let make = |name: &str, environment| {
        let mut profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
        (profile.name, profile.environment) = (name.into(), environment);
        profile.remember = Remember::Never;
        store.connections().save(&profile).recv_blocking().unwrap();
        profile
    };
    let test = make("Test", Environment::Test);
    let live = make("Live", Environment::Production);
    Some(Setup {
        folder,
        store,
        test,
        live,
    })
}

fn sql(profile: &ConnectionProfile, sql: &str) -> Step {
    Step {
        id: Uuid::new_v4(),
        connection: profile.id,
        connection_name: profile.name.clone(),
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

impl Setup {
    fn export(&self, name: &str) -> Step {
        let job = Job::Export(Export {
            sources: vec![Source::Query {
                sql: "select 1 as a".into(),
                name: "a".into(),
                table: None,
            }],
            format: ExportFormat::Csv(Default::default()),
            compression: Default::default(),
            target: Target::File(self.path(name)),
            if_exists: IfExists::Fail,
        });
        Step {
            job,
            ..sql(&self.test, "")
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn save(&self, steps: Vec<Step>) -> Schedule {
        let schedule = Schedule {
            id: Uuid::new_v4(),
            plan: Plan {
                name: format!("Job {}", Uuid::new_v4().simple()),
                when: When::Daily {
                    at: Clock::new(3, 0),
                },
                catch_up: true,
                steps,
                go_on: false,
                mail: None,
            },
            is_paused: false,
        };
        self.store(&schedule);
        schedule
    }

    fn store(&self, schedule: &Schedule) {
        self.store
            .schedules()
            .save(schedule)
            .recv_blocking()
            .unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_otterbase"));
        command
            .env_clear()
            // Without this, the keychain of whoever runs the tests is found.
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus")
            .env("OTTERBASE_DATA_DIR", self.folder.path().join("data"))
            // The same for systemd.
            .env("XDG_RUNTIME_DIR", "/nonexistent")
            .env("XDG_CONFIG_HOME", self.folder.path().join("config"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(Stdio::null())
            .arg("schedule")
            .args(args);
        command
    }

    fn start(&self, schedule: &Schedule) -> Child {
        let mut command = self.command(&["run", &schedule.id.to_string(), "--by-timer"]);
        command
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[track_caller]
    fn run(&self, schedule: &Schedule, code: i32) -> ScheduleRun {
        let output = self.start(schedule).wait_with_output().unwrap();
        assert_code(&output, code);
        assert_eq!(output.stdout, b"");
        self.runs(schedule).remove(0)
    }

    fn runs(&self, schedule: &Schedule) -> Vec<ScheduleRun> {
        self.store
            .schedules()
            .runs(schedule.id)
            .recv_blocking()
            .unwrap()
    }

    /// Waits until the newest run is going.
    fn wait_for_start(&self, schedule: &Schedule) {
        let start = Instant::now();
        while !self
            .runs(schedule)
            .first()
            .is_some_and(|run| run.state == RunState::Running)
        {
            assert!(start.elapsed() < Duration::from_secs(20));
            sleep(Duration::from_millis(20));
        }
        // Long enough to be in the middle of the statement.
        sleep(Duration::from_millis(700));
    }
}

#[track_caller]
fn assert_code(output: &Output, code: i32) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{error}");
}

#[test]
fn steps_run_in_order_until_one_fails() {
    let Some(setup) = setup() else { return };
    let mut job = setup.save(vec![
        sql(&setup.test, "select 1"),
        sql(&setup.test, "select nonsense"),
        setup.export("late.csv"),
    ]);
    let run = setup.run(&job, 1);
    assert_eq!(run.state, RunState::Failed);
    assert!(run.summary.contains("nonsense") && !run.by_hand, "{run:?}");
    assert!(run.log.contains("1 step was left out"), "{}", run.log);
    assert!(!setup.path("late.csv").exists());

    job.plan.go_on = true;
    setup.store(&job);
    let run = setup.run(&job, 1);
    assert_eq!(run.state, RunState::Failed);
    assert!(setup.path("late.csv").exists());

    // By its name, as a person does.
    job.plan.steps.remove(1);
    setup.store(&job);
    let output = setup.command(&["run", &job.plan.name]).output().unwrap();
    assert_code(&output, 0);
    let run = setup.runs(&job).remove(0);
    assert!(run.by_hand && run.state == RunState::Done, "{run:?}");
    let list = setup.command(&["list", "--json"]).output().unwrap();
    let list: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(list[0]["last"]["state"], "done");
    assert_eq!(list[0]["next"], serde_json::Value::Null);
    // Elsewhere, this would reach the jobs of whoever runs the tests.
    if cfg!(target_os = "linux") {
        let sync = setup.command(&["sync"]).output().unwrap();
        assert_code(&sync, 7);
        let error = String::from_utf8_lossy(&sync.stderr).into_owned();
        assert!(error.contains("systemd isn't running"), "{error}");
        assert!(!setup.path("config").exists());
    }
}

#[test]
fn imports_and_test_data_can_run_again() {
    let Some(setup) = setup() else { return };
    let prepare = "drop schema if exists jobs_again cascade; create schema jobs_again;
        create table jobs_again.made (id uuid primary key, n int not null unique)";
    setup.run(&setup.save(vec![sql(&setup.test, prepare)]), 0);
    fs::write(setup.path("new.csv"), "id,name\n1,a\n2,b\n").unwrap();
    let import = Job::Import(Import {
        file: setup.path("new.csv"),
        format: read::InputFormat::Csv(Default::default()),
        values: Default::default(),
        table: ObjectName::new("jobs_again", "new"),
        create: Some(NewTable {
            columns: ["id", "name"]
                .map(|name| NewColumn {
                    name: name.into(),
                    type_name: "text".into(),
                })
                .into(),
            primary_key: Vec::new(),
            if_missing: true,
        }),
        columns: ["id", "name"]
            .map(|name| Mapping {
                from: name.into(),
                to: name.into(),
            })
            .into(),
        mode: ImportMode::Insert,
        truncate: false,
        commit: Default::default(),
        on_error: Default::default(),
    });
    let made = Job::Generate(Generate {
        table: ObjectName::new("jobs_again", "made"),
        rows: 10,
        seed: 1,
        columns: [
            ("id", Generator::Uuid),
            ("n", Generator::Sequence { start: 1, step: 1 }),
        ]
        .map(|(column, generator)| ColumnPlan {
            column: column.into(),
            generator,
            nulls: 0,
        })
        .into(),
        truncate: false,
        commit: Default::default(),
    });
    let step = |job| Step {
        job,
        ..sql(&setup.test, "")
    };
    let job = setup.save(vec![step(import), step(made)]);
    setup.run(&job, 0);
    // The rows depend on the second in which they are made.
    sleep(Duration::from_millis(1100));
    setup.run(&job, 0);
    let count = "select 1 / (count(*) = 4)::int from jobs_again.new;
        select 1 / (count(*) = 20 and max(n) = 20)::int from jobs_again.made; drop schema jobs_again cascade";
    setup.run(&setup.save(vec![sql(&setup.test, count)]), 0);
}

/// The definitions first, and then the rows, from another connection. That
/// one is production, but only read from.
#[test]
fn a_schema_follows_another_connection() {
    let Some(setup) = setup() else { return };
    let prepare = "drop schema if exists jobs_now, jobs_wanted cascade;
        create schema jobs_now; create schema jobs_wanted;
        create table jobs_now.a (id int primary key);
        insert into jobs_now.a values (1), (2);
        create table jobs_now.own (id int);
        create table jobs_wanted.a (id int primary key, name text);
        insert into jobs_wanted.a values (2, 'two'), (3, 'three')";
    setup.run(&setup.save(vec![sql(&setup.test, prepare)]), 0);
    let live = || Other::new(setup.live.id, "Live");
    let mut schemas = CompareSchemas::new(Wanted::Connection(live()));
    schemas.schemas = vec![SchemaPair {
        now: Some("jobs_now".into()),
        wanted: Some("jobs_wanted".into()),
    }];
    schemas.then = Then::Run;
    let rows = SyncRows {
        from: live(),
        tables: vec![TablePair::new(
            ObjectName::new("jobs_now", "a"),
            ObjectName::new("jobs_wanted", "a"),
        )],
        choice: Default::default(),
        options: Default::default(),
        then: Then::Run,
    };
    let step = |job| Step {
        job,
        ..sql(&setup.test, "")
    };
    let job = setup.save(vec![
        step(Job::CompareSchemas(schemas)),
        step(Job::SyncRows(rows)),
    ]);
    // The second time there is nothing to do, which is fine.
    for _ in 0..2 {
        let run = setup.run(&job, 0);
        assert_eq!(run.state, RunState::Done, "{run:?}");
        let check = "select 1 / (count(*) = 3 and max(name) = 'two')::int from jobs_now.a;
            select 1 / (count(*) = 0)::int from jobs_now.own";
        setup.run(&setup.save(vec![sql(&setup.test, check)]), 0);
    }

    // The other way round it is production that changes, which nobody has
    // agreed to.
    let mut back = CompareSchemas::new(Wanted::Connection(Other::new(setup.test.id, "Test")));
    back.schemas = vec![SchemaPair {
        now: Some("jobs_wanted".into()),
        wanted: Some("jobs_now".into()),
    }];
    back.then = Then::Run;
    let step = Step {
        job: Job::CompareSchemas(back),
        ..sql(&setup.live, "")
    };
    setup.run(&setup.save(vec![step]), 4);
    let done = "select 1 / (to_regclass('jobs_wanted.own') is null)::int;
        drop schema jobs_now, jobs_wanted cascade";
    setup.run(&setup.save(vec![sql(&setup.test, done)]), 0);
}

#[test]
fn keeps_the_last_files_and_deletes_only_its_own() {
    let Some(setup) = setup() else { return };
    let mut step = setup.export("shop-{date}-{time}.csv");
    step.keep = Some(2);
    let job = setup.save(vec![step]);
    // Somebody else's, with a name as if the job had written it.
    let foreign = setup.path("shop-2020-01-01-03-00-00.csv");
    fs::write(&foreign, "mine").unwrap();
    let names = || {
        let entries = fs::read_dir(setup.folder.path()).unwrap().flatten();
        let names = entries.map(|entry| entry.file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|name| name.ends_with(".csv")).collect();
        names.sort();
        names
    };
    let mut seen = Vec::new();
    for _ in 0..3 {
        setup.run(&job, 0);
        seen.push(names().pop().unwrap());
        sleep(Duration::from_millis(1100));
    }
    assert_eq!(
        names(),
        [&seen[1][..], &seen[2]].iter().fold(
            vec!["shop-2020-01-01-03-00-00.csv".to_owned()],
            |mut all, name| {
                all.push((*name).to_owned());
                all
            },
        )
    );
    // One that somebody changed since is theirs now.
    fs::write(setup.path(&seen[1]), "notes").unwrap();
    let run = setup.run(&job, 0);
    assert!(run.log.contains("changed since"), "{}", run.log);
    assert_eq!(fs::read_to_string(setup.path(&seen[1])).unwrap(), "notes");
    assert_eq!(fs::read_to_string(&foreign).unwrap(), "mine");
}

#[test]
fn a_name_without_a_date_replaces_only_its_own_file() {
    let Some(setup) = setup() else { return };
    let job = setup.save(vec![setup.export("report.csv")]);
    let path = setup.path("report.csv");
    fs::write(&path, "mine").unwrap();
    let run = setup.run(&job, 5);
    assert!(run.summary.contains("exists already"), "{run:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
    fs::remove_file(&path).unwrap();
    setup.run(&job, 0);
    setup.run(&job, 0);
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\n1\n");
    fs::write(&path, "changed").unwrap();
    setup.run(&job, 5);
    assert_eq!(fs::read_to_string(&path).unwrap(), "changed");
}

#[test]
fn production_changes_only_as_agreed() {
    let Some(setup) = setup() else { return };
    // Reading needs no consent.
    let job = setup.save(vec![sql(&setup.live, "select 1")]);
    setup.run(&job, 0);

    let text = "create temp table a (b int)";
    let mut job = setup.save(vec![sql(&setup.live, text)]);
    let run = setup.run(&job, 4);
    assert!(run.summary.contains("“Live”"), "{run:?}");
    let step = &mut job.plan.steps[0];
    step.agreed = Some(fingerprint(step, &setup.live.params, text));
    setup.store(&job);
    setup.run(&job, 0);
    // The consent is for this SQL and no other.
    if let Job::RunSql(run) = &mut job.plan.steps[0].job {
        run.sql = Sql::Text("create temp table a (b int); drop table a".into());
    }
    setup.store(&job);
    setup.run(&job, 4);

    // The same for a file whose content changes.
    let path = setup.path("nightly.sql");
    fs::write(&path, text).unwrap();
    let mut step = sql(&setup.live, "");
    if let Job::RunSql(run) = &mut step.job {
        run.sql = Sql::File(path.clone());
    }
    step.agreed = Some(fingerprint(&step, &setup.live.params, text));
    let job = setup.save(vec![step]);
    setup.run(&job, 0);
    fs::write(&path, "drop table if exists nothing_like_this").unwrap();
    setup.run(&job, 4);

    // A connection can become a production one later.
    let job = setup.save(vec![sql(&setup.test, text)]);
    setup.run(&job, 0);
    let mut test = setup.test.clone();
    test.environment = Environment::Production;
    setup
        .store
        .connections()
        .save(&test)
        .recv_blocking()
        .unwrap();
    setup.run(&job, 4);
}

/// A server that asks everybody for a password, and nothing more.
fn wants_password() -> u16 {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            // It reads who is there, and answers that it wants a password.
            let mut buffer = [0; 1024];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, 3]);
            let _ = stream.read(&mut buffer);
        }
    });
    port
}

#[test]
fn says_clearly_what_is_missing() {
    let Some(setup) = setup() else { return };
    let job = setup.save(vec![sql(&setup.test, "select 1")]);
    let port = wants_password();
    let url = format!("postgres://otter@127.0.0.1:{port}/a?sslmode=disable");
    let mut test = setup.test.clone();
    // There is no keychain here, and nobody who could be asked. Only macOS
    // always has one, but without this password.
    test.params = parse_url(&url).unwrap().0;
    test.remember = Remember::Keychain;
    setup
        .store
        .connections()
        .save(&test)
        .recv_blocking()
        .unwrap();
    let begun = Instant::now();
    let (code, missing) = match cfg!(target_os = "macos") {
        true => (3, "password"),
        false => (9, "keychain"),
    };
    let run = setup.run(&job, code);
    assert!(run.summary.contains(missing), "{run:?}");
    assert!(begun.elapsed() < Duration::from_secs(5));
    setup
        .store
        .connections()
        .delete(test.id)
        .recv_blocking()
        .unwrap();
    let run = setup.run(&job, 2);
    assert_eq!(run.summary, "The connection “Test” was deleted.");
    assert_eq!(
        setup
            .store
            .schedules()
            .unseen()
            .recv_blocking()
            .unwrap()
            .len(),
        2
    );

    setup
        .store
        .schedules()
        .delete(job.id)
        .recv_blocking()
        .unwrap();
    assert_code(&setup.start(&job).wait_with_output().unwrap(), 2);
}

#[test]
fn never_runs_twice_at_the_same_time() {
    let Some(setup) = setup() else { return };
    let job = setup.save(vec![sql(&setup.test, "select pg_sleep(2.5)")]);
    let first = setup.start(&job);
    setup.wait_for_start(&job);
    let skipped = setup.run(&job, 10);
    assert_eq!(skipped.state, RunState::Skipped);
    assert_code(&first.wait_with_output().unwrap(), 0);
    let states: Vec<_> = setup.runs(&job).iter().map(|run| run.state).collect();
    assert_eq!(states, [RunState::Skipped, RunState::Done]);
}

#[test]
fn a_run_that_was_stopped_or_killed_is_no_mystery() {
    let Some(setup) = setup() else { return };
    let mut job = setup.save(vec![sql(&setup.test, "select pg_sleep(30)")]);
    let child = setup.start(&job);
    setup.wait_for_start(&job);
    let pid = child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    assert_code(&child.wait_with_output().unwrap(), 130);
    assert_eq!(setup.runs(&job)[0].summary, "It was stopped.");

    let mut child = setup.start(&job);
    setup.wait_for_start(&job);
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(setup.runs(&job)[0].state, RunState::Running);
    job.plan.steps = vec![sql(&setup.test, "select 1")];
    setup.store(&job);
    setup.run(&job, 0);
    let runs = setup.runs(&job);
    assert!(runs[1].summary.contains("cut off"), "{:?}", runs[1]);
    assert_eq!(runs[1].state, RunState::Failed);
}

/// The messages with this subject at the server that wants no login.
fn arrived(subject: &str) -> Vec<serde_json::Value> {
    use std::io::{Read as _, Write as _};
    let mut stream = std::net::TcpStream::connect("127.0.0.1:56525").unwrap();
    let request = "GET /api/v1/messages?limit=500 HTTP/1.0\r\nHost: localhost\r\n\r\n";
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let body = answer.split_once("\r\n\r\n").unwrap().1;
    let all: serde_json::Value = serde_json::from_str(body).unwrap();
    let all = all["messages"].as_array().unwrap().iter();
    all.filter(|mail| mail["Subject"].as_str().unwrap().contains(subject))
        .cloned()
        .collect()
}

#[test]
fn mail_is_sent_as_wanted_and_never_otherwise() {
    if std::env::var_os("OTTERBASE_TEST_MAIL").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_MAIL is not set");
        return;
    }
    let Some(setup) = setup() else { return };
    let mut job = setup.save(vec![setup.export("report.csv")]);
    let name = job.plan.name.clone();
    let set = |key: &str, value: serde_json::Value| {
        setup
            .store
            .settings()
            .set(key, &value)
            .recv_blocking()
            .unwrap();
    };
    // A rule without a server says so, and the work still counts.
    job.plan.mail = Some(MailRule {
        when: MailWhen::Always,
        to: vec!["a@example.com".into()],
        attach: Attach::Files,
    });
    setup.store(&job);
    let run = setup.run(&job, 8);
    assert!(
        run.state == RunState::Partial && run.log.contains("No mail server"),
        "{run:?}"
    );

    let server = MailServer {
        host: "127.0.0.1".into(),
        port: 55525,
        security: MailSecurity::None,
        user: String::new(),
        from: "otter@example.com".into(),
    };
    set("mail.server", serde_json::to_value(server).unwrap());
    setup.run(&job, 0);
    let found = arrived(&name);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["Attachments"], 1);
    // Nothing fits, so the mail says where the file is.
    set("mail.limit", 0.into());
    setup.run(&job, 0);
    let found = arrived(&name);
    assert_eq!(
        (found.len(), found[0]["Attachments"].as_u64()),
        (2, Some(0))
    );
    assert!(
        found[0]["Snippet"].as_str().unwrap().contains("too large"),
        "{found:?}"
    );

    // A server alone sends nothing, and neither does a rule for failures.
    job.plan.mail = None;
    setup.store(&job);
    setup.run(&job, 0);
    job.plan.mail = Some(MailRule {
        when: MailWhen::Failure,
        to: vec!["a@example.com".into()],
        attach: Attach::Nothing,
    });
    setup.store(&job);
    setup.run(&job, 0);
    assert_eq!(arrived(&name).len(), 2);
    job.plan.steps = vec![sql(&setup.test, "select nonsense")];
    setup.store(&job);
    setup.run(&job, 1);
    let found = arrived(&name);
    assert_eq!(found.len(), 3);
    assert!(found[0]["Subject"].as_str().unwrap().ends_with("failed"));
}

/// Needs no server.
#[test]
fn a_database_file_is_backed_up() {
    let folder = tempfile::tempdir().unwrap();
    let (store, opened) = Store::open(Some(folder.path().join("data")));
    opened.recv_blocking().unwrap();
    let file = folder.path().join("a.db");
    std::fs::write(&file, "").unwrap();
    let mut profile = ConnectionProfile::new(parse_url(file.to_str().unwrap()).unwrap().0);
    profile.name = "File".into();
    store.connections().save(&profile).recv_blocking().unwrap();
    let setup = Setup {
        folder,
        store,
        test: profile.clone(),
        live: profile.clone(),
    };
    let copy = setup.path("copy.db");
    let backup = Step {
        job: Job::Backup(otterbase_core::transfer::Backup::new(copy.clone())),
        ..sql(&profile, "")
    };
    let job = setup.save(vec![
        sql(&profile, "create table t (a); insert into t values (1)"),
        backup,
    ]);
    let run = setup.run(&job, 0);
    assert_eq!(run.state, RunState::Done, "{run:?}");
    let start = std::fs::read(&copy).unwrap();
    assert!(start.starts_with(b"SQLite format 3\0"));

    // The file went away. No empty one takes its place.
    std::fs::remove_file(&file).unwrap();
    let run = setup.run(&job, 3);
    assert_eq!(run.state, RunState::Failed);
    assert!(run.summary.contains("no file"), "{run:?}");
    assert!(!file.exists());
}

/// Needs no server.
#[test]
fn a_database_file_follows_another_one() {
    let folder = tempfile::tempdir().unwrap();
    let (store, opened) = Store::open(Some(folder.path().join("data")));
    opened.recv_blocking().unwrap();
    let [now, wanted] = [("Now", "now.db"), ("Wanted", "wanted.db")].map(|(name, file)| {
        let file = folder.path().join(file);
        std::fs::write(&file, "").unwrap();
        let mut profile = ConnectionProfile::new(parse_url(file.to_str().unwrap()).unwrap().0);
        profile.name = name.into();
        store.connections().save(&profile).recv_blocking().unwrap();
        profile
    });
    let setup = Setup {
        folder,
        store,
        test: now.clone(),
        live: wanted.clone(),
    };
    setup.run(
        &setup.save(vec![
            sql(
                &now,
                "create table a (id integer primary key); insert into a values (1), (2); \
                 create table own (id)",
            ),
            sql(
                &wanted,
                "create table a (id integer primary key, name); \
                 insert into a values (2, 'two'), (3, 3)",
            ),
        ]),
        0,
    );
    let other = || Other::new(wanted.id, "Wanted");
    let mut schemas = CompareSchemas::new(Wanted::Connection(other()));
    schemas.then = Then::Run;
    let table = |name| ObjectName::new("main", name);
    let rows = SyncRows {
        from: other(),
        tables: vec![TablePair::new(table("a"), table("a"))],
        choice: Default::default(),
        options: Default::default(),
        then: Then::Run,
    };
    let copy = CopyTables {
        if_there: IfThere::Replace,
        ..CopyTables::new(vec![CopyTable::new(table("a"), table("copy"))])
    };
    let jobs = [
        Job::CompareSchemas(schemas),
        Job::SyncRows(rows),
        Job::Copy(Copy::new(other(), copy)),
    ];
    let job = setup.save(
        jobs.map(|job| Step {
            job,
            ..sql(&now, "")
        })
        .into(),
    );
    for _ in 0..2 {
        let run = setup.run(&job, 0);
        assert_eq!(run.state, RunState::Done, "{run:?}");
        // Fails unless all is as it should be.
        let check = "create temp table t (x check (x)); insert into t values
            ((select group_concat(id || ifnull(typeof(name), '-'), ' ') from a)
                = '1null 2text 3integer'),
            ((select count(*) from (select * from copy except select * from a)) = 0),
            ((select count(*) from copy) = 2), ((select count(*) from own) = 0)";
        setup.run(&setup.save(vec![sql(&now, check)]), 0);
    }
}
