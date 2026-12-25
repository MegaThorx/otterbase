//! The program as scripts use it: without a display, a session bus, or
//! anything else in its environment.
#![cfg(unix)]

use std::{
    fs,
    io::Write as _,
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use otterbase_core::{ConnectionProfile, Environment, parse_url};
use otterbase_store::Store;
use tempfile::TempDir;

struct Setup {
    folder: TempDir,
    url: String,
}

fn setup() -> Option<Setup> {
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_URL is not set");
        return None;
    };
    let folder = tempfile::tempdir().unwrap();
    let (store, opened) = Store::open(Some(folder.path().join("data")));
    opened.recv_blocking().unwrap();
    for (name, environment, read_only) in [
        ("Test", Environment::Test, false),
        ("Live", Environment::Production, false),
        ("Reader", Environment::Unspecified, true),
    ] {
        let mut profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
        profile.name = name.into();
        profile.environment = environment;
        profile.params.read_only = read_only;
        store.connections().save(&profile).recv_blocking().unwrap();
    }
    Some(Setup { folder, url })
}

impl Setup {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_otterbase"));
        command
            .env_clear()
            // Without this, the keychain of whoever runs the tests is found.
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus")
            .env("OTTERBASE_DATA_DIR", self.folder.path().join("data"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .current_dir(self.folder.path())
            .stdin(Stdio::null())
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// What it writes, if it works.
    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {error}");
        String::from_utf8(output.stdout).unwrap()
    }

    #[track_caller]
    fn fails(&self, args: &[&str], code: i32, says: &str) {
        let output = self.run(args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {error}");
        assert!(error.contains(says), "{args:?}: {error}");
        assert_eq!(output.stdout, b"", "{args:?}");
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.folder.path().join(name)
    }
}

fn parts(folder: &Path) -> usize {
    let entries = fs::read_dir(folder).unwrap().flatten();
    let is_part = |name: &str| name.starts_with(".otterbase-");
    entries
        .filter(|entry| is_part(&entry.file_name().to_string_lossy()))
        .count()
}

#[test]
fn runs_sql_with_stable_exit_codes() {
    let Some(setup) = setup() else { return };
    let run = |sql: &str| setup.ok(&["run", "-c", "test", "-e", sql]);
    assert_eq!(run("select 1 as a, null as b, '' as c"), "a,b,c\n1,,\"\"\n");
    assert_eq!(run("select 1 a; select 2 b"), "a\n1\n\nb\n2\n");
    let json = ["run", "-c", "Test", "-f", "jsonl", "-e", "select 1.10 a"];
    assert_eq!(setup.ok(&json), "{\"a\": 1.10}\n");

    setup.fails(&["run", "-c", "Test", "-e", "select x"], 1, "Line 1: ");
    setup.fails(&["run", "-c", "Test"], 2, "");
    setup.fails(&["run", "-c", "Nobody", "-e", "select 1"], 2, "no saved");
    setup.fails(&["run", "-e", "select 1"], 2, "OTTERBASE_URL");
    let nowhere = [
        "run",
        "--url",
        "postgres://a@127.0.0.1:1/a",
        "-e",
        "select 1",
    ];
    setup.fails(&nowhere, 3, "");
    let secret = "postgres://a:geheim@127.0.0.1:1/a";
    let output = setup.run(&["run", "--url", secret, "-e", "select 1"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("geheim"));
    setup.fails(&["run", "-c", "Test", "missing.sql"], 5, "doesn't exist");

    // From the environment, and from standard input.
    let mut child = setup
        .command(&["run", "-"])
        .env("OTTERBASE_URL", &setup.url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"select 5 n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.stdout, b"n\n5\n");
}

#[test]
fn protects_production() {
    let Some(setup) = setup() else { return };
    setup.ok(&["run", "-c", "Live", "-e", "select 1"]);
    let create = "create temp table a (b int)";
    setup.fails(
        &["run", "-c", "Live", "-e", create],
        4,
        "--allow-production",
    );
    let allowed = ["run", "-c", "Live", "--allow-production", "-e"];
    setup.ok(&[&allowed[..], &[create]].concat());
    let drop = "create temp table a (b int); drop table a";
    setup.fails(&[&allowed[..], &[drop]].concat(), 4, "--allow-destructive");
    setup.ok(&[&allowed[..], &[drop, "--allow-destructive"]].concat());
    let create = ["run", "-c", "Reader", "-e", "create table a (b int)"];
    setup.fails(&create, 4, "read-only");
    fs::write(setup.path("a.csv"), "id\n1\n").unwrap();
    let import = ["import", "-c", "Live", "a.csv", "nothing", "--create"];
    setup.fails(&import, 4, "--allow-production");
}

#[test]
fn there_and_back_through_files() {
    let Some(setup) = setup() else { return };
    let run = |sql: &str| setup.ok(&["run", "-q", "-c", "Test", "-e", sql]);
    run(
        "drop schema if exists cli_files cascade; create schema cli_files; \
         create table cli_files.a (id int primary key, name text, data jsonb); \
         insert into cli_files.a select n, 'name ' || n, '{\"a\": {\"b\": 1}}' \
         from generate_series(1, 500) n; create table cli_files.b (like cli_files.a including all)",
    );
    let sum = |table: &str| {
        run(&format!(
            "select md5(string_agg(t::text, '' order by id)) from cli_files.{table} t"
        ))
    };
    for name in ["a.csv", "a.tsv.gz", "a.json", "a.jsonl.zst", "a.xlsx"] {
        setup.ok(&["export", "-c", "Test", "cli_files.a", "-o", name]);
        let export = ["export", "-c", "Test", "cli_files.a", "-o", name];
        setup.fails(&export, 5, "exists already");
        setup.ok(&["import", "-c", "Test", name, "cli_files.b", "--truncate"]);
        assert_eq!(sum("a"), sum("b"), "{name}");
    }
    let sql = setup.ok(&[
        "export",
        "-c",
        "Test",
        "cli_files.a",
        "-f",
        "sql",
        "--definitions",
    ]);
    assert!(sql.contains("CREATE TABLE cli_files.a"));
    setup.ok(&[
        "import",
        "-c",
        "Test",
        "a.csv",
        "cli_files.new",
        "--create",
        "--primary-key",
        "id",
    ]);
    assert_eq!(run("select count(*) from cli_files.new"), "count\n500\n");

    // Errors that were allowed are not quite success.
    fs::write(setup.path("bad.csv"), "id,name\n1,x\n900,y\nz,z\n").unwrap();
    let import = ["import", "-c", "Test", "bad.csv", "cli_files.b"];
    setup.fails(&import, 6, "Line 2");
    let more = [
        "--on-conflict",
        "update",
        "--key",
        "id",
        "--skip-errors",
        "--rejects",
        "rest.csv",
    ];
    setup.fails(&[&import[..], &more].concat(), 8, "Line 4");
    assert!(
        fs::read_to_string(setup.path("rest.csv"))
            .unwrap()
            .contains("4,")
    );

    // A job is data that runs again.
    let job = [
        "export",
        "-c",
        "Test",
        "cli_files.b",
        "-o",
        "b.csv",
        "--save-job",
        "job.json",
    ];
    setup.ok(&job);
    assert!(!setup.path("b.csv").exists());
    setup.ok(&["job", "-c", "Test", "job.json"]);
    assert!(setup.path("b.csv").exists());

    let preview = [
        "generate",
        "-c",
        "Test",
        "cli_files.a",
        "-r",
        "3",
        "--preview",
    ];
    let preview = setup.ok(&preview);
    assert!(preview.starts_with("id,name,data\n501,"), "{preview}");
    setup.ok(&["generate", "-c", "Test", "cli_files.a", "-r", "300"]);
    assert_eq!(run("select count(*) from cli_files.a"), "count\n800\n");

    let has_programs = Command::new("pg_dump").arg("--version").output().is_ok();
    if has_programs {
        let before = sum("a");
        setup.ok(&["backup", "-c", "Test", "-n", "cli_files", "-o", "a.dump"]);
        let list = setup.ok(&["restore", "--list", "a.dump"]);
        assert!(
            list.contains("TABLE DATA            cli_files.a\n"),
            "{list}"
        );
        run("truncate cli_files.a");
        let rows = [
            "restore",
            "-c",
            "Test",
            "a.dump",
            "-t",
            "cli_files.a",
            "--rows-only",
        ];
        setup.ok(&rows);
        assert_eq!(sum("a"), before);
        setup.fails(
            &["restore", "-c", "Live", "a.dump", "--clean"],
            4,
            "production",
        );
        setup.fails(&["restore", "-c", "Reader", "a.dump"], 4, "read-only");
        setup.ok(&["backup", "-c", "Test", "-n", "cli_files", "-o", "a.sql"]);
        let part = ["restore", "-c", "Test", "a.sql", "-t", "cli_files.a"];
        setup.fails(&part, 2, "as a whole");
        let programs = ["backup", "-c", "Test", "-o", "b.dump", "--programs", "data"];
        setup.fails(&programs, 7, "Install the client programs");
    }
    run("drop schema cli_files cascade");
}

#[test]
fn an_interrupt_leaves_nothing() {
    let Some(setup) = setup() else { return };
    fs::write(setup.path("a.csv"), "old").unwrap();
    let args = [
        "export",
        "-c",
        "Test",
        "--overwrite",
        "--progress",
        "always",
        "-o",
        "a.csv",
        "--query",
        "select generate_series(1, 1000000000) n",
    ];
    let child = setup.command(&args).stderr(Stdio::piped()).spawn().unwrap();
    let started = Instant::now();
    while parts(setup.folder.path()) == 0 {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1500));
    let id = child.id().to_string();
    let kill = Command::new("kill").args(["-INT", &id]).status().unwrap();
    assert!(kill.success());
    let output = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(130), "{said}");
    assert!(said.contains(" rows"), "{said}");
    assert!(said.ends_with("Cancelled.\n"), "{said}");
    assert_eq!(parts(setup.folder.path()), 0);
    assert_eq!(fs::read_to_string(setup.path("a.csv")).unwrap(), "old");
}

#[test]
fn an_interrupt_stops_the_server_too() {
    let Some(setup) = setup() else { return };
    let mark = "cli_interrupt";
    let sql = format!("select pg_sleep(60) as {mark}");
    let count = format!(
        "select count(*) from pg_stat_activity where state = 'active' \
         and query like '%as {mark}%' and pid <> pg_backend_pid()"
    );
    let running = || setup.ok(&["run", "-c", "Test", "-e", &count]) == "count\n1\n";
    let args = ["run", "-c", "Test", "-e", &sql];
    let child = setup.command(&args).stderr(Stdio::piped()).spawn().unwrap();
    let started = Instant::now();
    while !running() {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(50));
    }
    let id = child.id().to_string();
    let kill = Command::new("kill").args(["-INT", &id]).status().unwrap();
    assert!(kill.success());
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(130));
    assert!(!running());
}

#[test]
fn full_and_forbidden_places() {
    let Some(setup) = setup() else { return };
    let query = "select repeat('x', 100) from generate_series(1, 100000)";
    let to = |place: &str| {
        let args = [
            "export", "-c", "Test", "--query", query, "-f", "csv", "-o", place,
        ];
        setup.run(&args)
    };
    // Only Linux has a place that is always full.
    if cfg!(target_os = "linux") {
        let output = to("/dev/full");
        assert_eq!(output.status.code(), Some(5));
        assert!(String::from_utf8_lossy(&output.stderr).contains("no space left"));
    }
    let output = to("missing/a.csv");
    assert_eq!(output.status.code(), Some(5));
}

/// Needs no server.
#[test]
fn works_with_database_files() {
    let folder = tempfile::tempdir().unwrap();
    let setup = Setup {
        folder,
        url: "a.db".into(),
    };
    let on = ["--url", "a.db"];
    // Nothing is created because of a typing error.
    let run = ["run", "--url", "a.db", "-e", "select 1"];
    setup.fails(&run, 3, "There is no file");
    assert!(!setup.path("a.db").exists());
    fs::write(setup.path("a.db"), "").unwrap();
    let run = |sql: &str| setup.ok(&[&["run", "-q"][..], &on, &["-e", sql]].concat());
    run(
        "create table a (id integer primary key, name text, data blob); \
         insert into a values (1, 'x', x'00ff'), (2, null, null), (3, 'a,\"b', x''); \
         create table b (id integer primary key, name text, data blob)",
    );
    let all = |table: &str| {
        run(&format!(
            "select group_concat(quote(id) || quote(name) || quote(data)) from {table}"
        ))
    };
    for name in ["a.csv", "a.tsv.gz", "a.json", "a.jsonl.zst", "a.xlsx"] {
        setup.ok(&[&["export"][..], &on, &["a", "-o", name]].concat());
        setup.ok(&[&["import"][..], &on, &[name, "main.b", "--truncate"]].concat());
        assert_eq!(all("a"), all("b"), "{name}");
    }

    // Two kinds of backups.
    let before = all("a");
    for (name, has_statements) in [("copy.db", false), ("copy.sql", true)] {
        let backup = [&["backup"][..], &on, &["-o", name]].concat();
        setup.ok(&backup);
        setup.fails(&backup, 5, "exists already");
        let start = fs::read(setup.path(name)).unwrap();
        assert_eq!(!start.starts_with(b"SQLite format 3\0"), has_statements);
        match has_statements {
            true => run("drop table a; drop table b"),
            false => run("delete from a; create table more (x)"),
        };
        let restore = [&["restore"][..], &on, &[name]].concat();
        if !has_statements {
            let now = all("a");
            setup.fails(&restore, 2, "isn't empty");
            assert_eq!(all("a"), now);
        }
        let clean = (!has_statements).then_some("--clean");
        setup.ok(&[&restore[..], clean.as_slice()].concat());
        assert_eq!(all("a"), before, "{name}");
        let more = run("select count(*) from sqlite_schema where name = 'more'");
        assert!(more.ends_with("\n0\n"), "{more}");
    }
    let part = [&["restore"][..], &on, &["copy.db", "-t", "a"]].concat();
    setup.fails(&part, 2, "as a whole");
    assert!(setup.ok(&["restore", "--list", "copy.db"]).contains(" a\n"));

    // Taking the place of a database that matters is asked for twice.
    let (store, opened) = Store::open(Some(setup.path("data")));
    opened.recv_blocking().unwrap();
    let url = setup.path("a.db").display().to_string();
    let mut profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    (profile.name, profile.environment) = ("Live".into(), Environment::Production);
    store.connections().save(&profile).recv_blocking().unwrap();
    let replace = ["restore", "-c", "Live", "copy.db", "--clean"];
    setup.fails(&replace, 4, "--allow-destructive");
    let allowed = [&replace[..], &["--allow-production"]].concat();
    setup.fails(&allowed, 4, "--allow-destructive");
    setup.ok(&[&allowed[..], &["--allow-destructive"]].concat());

    setup.ok(&[&["generate"][..], &on, &["b", "-r", "300"]].concat());
    assert!(run("select count(*) from b").ends_with("\n303\n"));
}

/// As after `2>&1 | head`: it ends without a word, and without a panic.
#[test]
fn ends_quietly_if_nobody_listens() {
    let folder = tempfile::tempdir().unwrap();
    let setup = Setup {
        folder,
        url: String::new(),
    };
    fs::write(setup.path("a.db"), "").unwrap();
    let many = "with recursive n (i) as (select 1 union all select i + 1 from n where i < 100000) \
                select i from n";
    let closed = || std::io::pipe().unwrap().1;
    let run = |sql, is_deaf: bool| {
        let mut command = setup.command(&["run", "--url", "a.db", "-e", sql]);
        command.stdout(closed());
        match is_deaf {
            true => command.stderr(closed()),
            false => command.stderr(Stdio::piped()),
        };
        let output = command.spawn().unwrap().wait_with_output().unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    assert_eq!(run(many, true), (Some(5), String::new()));
    assert_eq!(run("select nonsense", true).0, Some(1));
    let (code, said) = run(many, false);
    assert_eq!(code, Some(5));
    assert!(
        !said.contains("panicked") && !said.contains("written"),
        "{said}"
    );
    let mut list = setup.command(&["connections"]);
    let status = list.stdout(closed()).stderr(closed()).status().unwrap();
    assert!(matches!(status.code(), Some(0 | 5)), "{status}");

    // Neither the job nor the place to save one may be a database.
    setup.ok(&["run", "-q", "--url", "a.db", "-e", "create table a (id)"]);
    let before = fs::read(setup.path("a.db")).unwrap();
    setup.fails(
        &["job", "--url", "a.db", "a.db"],
        2,
        "is an SQLite database",
    );
    let save = [
        "run",
        "--url",
        "a.db",
        "-e",
        "select 1",
        "--save-job",
        "a.db",
    ];
    setup.fails(&save, 5, "is a database");
    assert_eq!(fs::read(setup.path("a.db")).unwrap(), before);
}

#[test]
fn compares_syncs_and_copies() {
    let Some(setup) = setup() else { return };
    let id = std::process::id();
    let (a, b) = (format!("cli_now_{id}"), format!("cli_wanted_{id}"));
    let run = |sql: &str| setup.ok(&["run", "-c", "Test", "-e", sql]);
    let says = |args: &[&str]| {
        let output = setup.run(args);
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{args:?}: {text}");
        text
    };
    run(&format!(
        "create schema {a}; create schema {b}; \
         create table {a}.t (id int primary key, v text, old int); \
         create table {a}.gone (id int); \
         create table {b}.t (id int primary key, v text, n numeric); \
         create view {b}.w as select id from {b}.t; \
         insert into {a}.t values (1, 'same', 1), (2, 'other', 1), (9, 'mine', 1); \
         insert into {b}.t values (1, 'same', 1), (2, 'changed', 1.50), (3, 'new', null)"
    ));
    let schemas = format!("{a}={b}");
    let compare = [
        "compare", "-c", "Test", "--from", "Reader", "--schema", &schemas,
    ];
    let with = |more: &[&'static str]| [&compare[..], more].concat();

    // Only looking changes nothing.
    let text = says(&compare);
    assert!(text.contains(&format!("{a}.t is different.")), "{text}");
    assert!(text.contains(&format!("{a}.gone is only here.")), "{text}");
    assert!(text.contains("3 differences."), "{text}");
    // Dropping a column loses values, and that needs a word of its own.
    setup.fails(&with(&["--apply"]), 4, "nothing was changed");
    let mut live = with(&["--apply", "--lose-data"]);
    live[2] = "Live";
    setup.fails(&live, 4, "production");
    live[2] = "Reader";
    setup.fails(&live, 4, "read-only");
    says(&with(&["-o", "migration.sql"]));
    let script = fs::read_to_string(setup.path("migration.sql")).unwrap();
    assert!(
        script.contains("DROP COLUMN old") && !script.contains("gone"),
        "{script}"
    );
    setup.fails(&with(&["-o", "migration.sql"]), 5, "exists");
    let text = says(&with(&["--apply", "--lose-data"]));
    assert!(text.contains("1 object that is only here stays"), "{text}");
    let text = says(&with(&["--apply", "--lose-data", "--drop"]));
    assert!(text.contains("1 difference, 1 statement run"), "{text}");
    assert!(says(&compare).contains("No differences."));

    // The same against a snapshot and a script.
    says(&[
        "snapshot",
        "-c",
        "Reader",
        "-o",
        "wanted.json.gz",
        "--schema",
        &b,
    ]);
    let args = [
        "compare",
        "-c",
        "Test",
        "--snapshot",
        "wanted.json.gz",
        "--schema",
        &schemas,
    ];
    assert!(says(&args).contains("No differences."));
    fs::write(
        setup.path("wanted.sql"),
        format!("create schema {a}; create table {a}.t (id int primary key);"),
    )
    .unwrap();
    let args = [
        "compare",
        "-c",
        "Test",
        "--script",
        "wanted.sql",
        "--schema",
        &a,
    ];
    let text = says(&args);
    assert!(text.contains(&format!("{a}.w is only here.")), "{text}");
    let left = "select count(*) from pg_database where datname like 'otterbase_compare_%'";
    assert_eq!(run(left), "count\n0\n");

    // Rows.
    let tables = format!("{a}.t={b}.t");
    let sync = ["sync", "-c", "Test", "--from", "Reader", &tables];
    let text = says(&sync);
    assert!(
        text.contains("1 missing, 2 different, 1 only here"),
        "{text}"
    );
    let rows = format!("select string_agg(id || v, ',' order by id) r from {a}.t");
    assert_eq!(run(&rows), "r\n\"1same,2other,9mine\"\n");
    let text = says(&[&sync[..], &["--apply"]].concat());
    assert!(text.contains("1 added, 2 changed, 0 deleted"), "{text}");
    assert_eq!(run(&rows), "r\n\"1same,2changed,3new,9mine\"\n");
    says(&[&sync[..], &["-o", "rows.sql", "--delete"]].concat());
    says(&["run", "-c", "Test", "rows.sql"]);
    assert_eq!(run(&rows), "r\n\"1same,2changed,3new\"\n");
    let mut live = [&sync[..], &["--apply"]].concat();
    live[2] = "Live";
    setup.fails(&live, 4, "production");

    // Copies, also from a job that was saved.
    let (from, to) = (format!("{b}.t"), format!("{a}.copy"));
    let table = format!("{from}={to}");
    let copy = ["copy", "-c", "Test", "--from", "Reader", &table];
    let sql = setup.ok(&[&copy[..], &["--dry-run"]].concat());
    assert!(sql.starts_with("CREATE TABLE"), "{sql}");
    assert!(says(&copy).contains("3 rows copied."));
    setup.fails(&copy, 2, "is there already");
    let saved = [
        &copy[..],
        &["--if-exists", "replace", "--save-job", "copy.json"],
    ]
    .concat();
    says(&saved);
    let job = fs::read_to_string(setup.path("copy.json")).unwrap();
    assert!(
        job.contains("\"replace\"") && !job.contains("postgres"),
        "{job}"
    );
    assert!(says(&["job", "-c", "Test", "copy.json"]).contains("3 rows copied."));
    // It would drop the table.
    setup.fails(
        &["job", "-c", "Live", "copy.json", "--allow-production"],
        4,
        "--allow-destructive",
    );
    setup.fails(&["copy", "-c", "Test", &table], 2, "--from");
    run(&format!("drop schema {a} cascade; drop schema {b} cascade"));
}

#[test]
fn a_mysql_connection_is_about_its_database() {
    let Some(setup) = setup() else { return };
    let Ok(url) = std::env::var("OTTERBASE_TEST_MYSQL_URL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_MYSQL_URL is not set");
        return;
    };
    let id = std::process::id();
    let (a, b) = (format!("cli_now_{id}"), format!("cli_wanted_{id}"));
    let server = &url[..url.rfind('/').unwrap() + 1];
    let (here, there) = (format!("{server}{a}"), format!("{server}{b}"));
    let run = |sql: &str| setup.ok(&["run", "--url", &url, "-e", sql]);
    run(&format!(
        "create database {a}; create database {b}; create table {b}.t (id int primary key)"
    ));
    let says = |args: &[&str]| {
        let output = setup.run(args);
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{args:?}: {text}");
        text
    };
    // Other databases of the server are none of its business.
    let text = says(&["compare", "--url", &here, "--from-url", &there]);
    assert!(text.contains("1 difference."), "{text}");
    says(&["snapshot", "--url", &there, "-o", "there.json"]);
    let compare = ["compare", "--url", &here, "--snapshot", "there.json"];
    let text = says(&compare);
    assert!(text.contains("1 difference."), "{text}");
    says(&[&compare[..], &["--apply", "--drop"]].concat());
    assert!(says(&compare).contains("No differences."));
    run(&format!("drop database {a}; drop database {b}"));
}

/// The same with files, which need no server unless one of them is asked to
/// take or give something.
#[test]
fn compares_syncs_and_copies_files() {
    let folder = tempfile::tempdir().unwrap();
    let setup = Setup {
        url: String::new(),
        folder,
    };
    let query = |file: &str, sql: &str| setup.ok(&["run", "--url", file, "-e", sql]);
    let make = |file: &str, sql: &str| {
        fs::write(setup.path(file), "").unwrap();
        setup.ok(&["run", "-q", "--url", file, "-e", sql]);
    };
    let says = |args: &[&str]| {
        let output = setup.run(args);
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{args:?}: {text}");
        text
    };
    let definition = "create table t (id integer primary key, v text, n numeric not null default 0);\
         create index by_v on t (v);";
    make(
        "now.db",
        "create table t (id integer primary key, v, old int); create table gone (id int); \
         insert into t values (1, 'same', 1), (2, 'other', 1), (9, 'mine', 1)",
    );
    make(
        "wanted.db",
        &format!(
            "{definition} insert into t values (1, 'same', 0), (2, 'changed', 1.5), \
             (3, 'new', 9007199254740993), (4, '007', 1)"
        ),
    );
    let compare = ["compare", "--url", "now.db", "--from-url", "wanted.db"];
    let with = |more: &[&'static str]| [&compare[..], more].concat();
    let text = says(&compare);
    assert!(text.contains("main.t is different."), "{text}");
    assert!(text.contains("main.gone is only here."), "{text}");
    setup.fails(&with(&["--apply"]), 4, "nothing was changed");
    says(&with(&["-o", "migration.sql"]));
    fs::copy(setup.path("now.db"), setup.path("copy.db")).unwrap();
    says(&["run", "--url", "copy.db", "migration.sql"]);
    says(&with(&["--apply", "--lose-data", "--drop"]));
    assert!(says(&compare).contains("No differences."));
    let args = ["compare", "--url", "copy.db", "--from-url", "wanted.db"];
    let text = says(&args);
    assert!(text.contains("1 difference."), "{text}");

    // Against a snapshot and a script. Neither may be taken for the other, nor
    // a database for one of them.
    says(&["snapshot", "--url", "wanted.db", "-o", "wanted.json"]);
    fs::write(setup.path("wanted.sql"), definition).unwrap();
    for wanted in [["--snapshot", "wanted.json"], ["--script", "wanted.sql"]] {
        let text = says(&[&["compare", "--url", "now.db"], &wanted[..]].concat());
        assert!(text.contains("No differences."), "{text}");
    }
    let before = fs::read(setup.path("wanted.db")).unwrap();
    for wrong in ["--snapshot", "--script"] {
        let args = ["compare", "--url", "now.db", wrong, "wanted.db"];
        setup.fails(&args, 2, "is an SQLite database");
    }
    let over = [
        "snapshot",
        "--url",
        "now.db",
        "-o",
        "wanted.db",
        "--overwrite",
    ];
    setup.fails(&over, 5, "is a database");
    let over = [
        "export",
        "--url",
        "now.db",
        "t",
        "-f",
        "csv",
        "-o",
        "wanted.db",
        "--overwrite",
    ];
    setup.fails(&over, 5, "is a database");
    assert_eq!(fs::read(setup.path("wanted.db")).unwrap(), before);

    // Rows.
    let sync = ["sync", "--url", "now.db", "--from-url", "wanted.db", "t"];
    let text = says(&sync);
    assert!(
        text.contains("2 missing, 1 different, 1 only here"),
        "{text}"
    );
    let no_triggers = [&sync[..], &["--apply", "--without-triggers"]].concat();
    setup.fails(&no_triggers, 2, "can't keep triggers from running");
    says(&[&sync[..], &["-o", "rows.sql"]].concat());
    let text = says(&[&sync[..], &["--apply", "--delete"]].concat());
    assert!(text.contains("2 added, 1 changed, 1 deleted"), "{text}");
    assert!(says(&sync).contains("No differences"));
    let kinds = "select group_concat(typeof(n) || n || typeof(v), ' ') r from t";
    assert_eq!(query("now.db", kinds), query("wanted.db", kinds));

    // Copies.
    let copy = ["copy", "--url", "new.db", "--from-url", "wanted.db", "t=u"];
    setup.fails(&copy, 3, "");
    assert!(!setup.path("new.db").exists());
    make("new.db", "select 1");
    let sql = setup.ok(&[&copy[..], &["--dry-run"]].concat());
    assert!(sql.starts_with("CREATE TABLE u"), "{sql}");
    assert!(says(&copy).contains("4 rows copied."));
    setup.fails(&copy, 2, "is there already");
    assert_eq!(
        query("new.db", &kinds.replace("from t", "from u")),
        query("wanted.db", kinds)
    );
    let itself = [
        "copy",
        "--url",
        "new.db",
        "--from-url",
        "./new.db",
        "u",
        "--if-exists",
        "replace",
    ];
    setup.fails(&itself, 2, "onto itself");
    let again = [&copy[..], &["--if-exists", "replace"]].concat();
    assert!(says(&again).contains("4 rows copied."));

    // To a server and back.
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        return;
    };
    let schema = format!("cli_file_{}", std::process::id());
    let run = |sql: &str| {
        let mut command = setup.command(&["run", "-e", sql]);
        let output = command.env("OTTERBASE_URL", &url).output().unwrap();
        assert!(output.status.success(), "{sql}");
        String::from_utf8(output.stdout).unwrap()
    };
    let with_server = |args: &[&str]| {
        let output = setup
            .command(args)
            .env("OTTERBASE_URL", &url)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{args:?}: {text}");
        text
    };
    run(&format!("create schema {schema}"));
    let there = [
        "copy",
        "--from-url",
        "wanted.db",
        "t",
        "--to-schema",
        &schema,
    ];
    assert!(with_server(&there).contains("4 rows copied."));
    let rows = format!("select n from {schema}.t order by id");
    assert_eq!(run(&rows), "n\n0\n1.5\n9007199254740993\n1\n");
    let text = with_server(&["sync", "--from-url", "wanted.db", &format!("{schema}.t=t")]);
    assert!(text.contains("No differences"), "{text}");
    run(&format!("drop schema {schema} cascade"));
}
