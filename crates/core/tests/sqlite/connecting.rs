use std::path::Path;

use otterbase_core::{
    ConnectError, ConnectErrorKind, ConnectionProfile, Core, Credentials, parse_url,
};

use crate::{File, all, common::fetch, one, run, setup};

fn fails(url: &str) -> ConnectError {
    fails_with(url, |_| {})
}

fn fails_with(url: &str, change: impl FnOnce(&mut ConnectionProfile)) -> ConnectError {
    let core = Core::new().unwrap();
    let mut profile = ConnectionProfile::new(parse_url(url).unwrap().0);
    change(&mut profile);
    let result = core
        .open(&profile, Credentials::default())
        .recv_blocking()
        .unwrap();
    result.err().unwrap()
}

#[test]
fn a_path_with_a_mistake_never_creates_a_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("missing.db");
    let url = path.to_str().unwrap();
    for url in [url.to_owned(), format!("sqlite://{url}?mode=rwc")] {
        let error = fails(&url);
        assert_eq!(error.kind, ConnectErrorKind::Unreachable);
        assert!(error.message.starts_with("There is no file"), "{error}");
    }
    let file = File::new("");
    let error = fails_with(&file.path, |profile| {
        profile
            .params
            .options
            .insert("attach:old".into(), url.into());
    });
    assert!(
        error
            .message
            .contains("The attached database old can't be opened. There is no")
    );
    let session = file.session();
    assert!(fetch(&session, &format!("attach '{url}' as b")).is_err());
    assert!(!path.exists());
}

#[test]
fn says_what_is_wrong_with_a_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
    std::fs::write(path("text.db"), "This is only some text.\n".repeat(400)).unwrap();
    let error = fails(&path("text.db"));
    assert_eq!(error.kind, ConnectErrorKind::Refused);
    assert!(
        error
            .message
            .ends_with("isn't an SQLite database, or it is encrypted."),
        "{error}"
    );
    let error = fails(&format!("sqlite://{}", folder.path().to_str().unwrap()));
    assert!(error.message.ends_with("is a folder."), "{error}");

    let file = File::new("create table t (a)");
    let other = file.other();
    other.execute_batch("begin exclusive").unwrap();
    let error = fails_with(&file.path, |profile| {
        profile
            .params
            .options
            .insert("busy_timeout".into(), "1".into());
    });
    assert!(
        error.message.contains("locked by another program"),
        "{error}"
    );
}

#[test]
fn new_files_are_databases_and_replace_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("new.db");
    let sqlite = otterbase_core::driver::by_id("sqlite").unwrap();
    sqlite.create_file(path.to_str().unwrap()).unwrap();
    assert!(
        std::fs::read(&path)
            .unwrap()
            .starts_with(b"SQLite format 3\0")
    );
    std::fs::write(&path, "mine").unwrap();
    let error = sqlite.create_file(path.to_str().unwrap()).unwrap_err();
    assert!(error.message.ends_with("exists already."));
    assert_eq!(std::fs::read(&path).unwrap(), b"mine");
}

#[test]
fn sessions_share_a_database_in_memory_and_connections_dont() {
    let (_core, connection) = crate::common::open_url(":memory:", |_| {});
    let first = connection.open_session().recv_blocking().unwrap().unwrap();
    setup(&first, "create table t (a); insert into t values (1)");
    drop(first);
    let second = connection.open_session().recv_blocking().unwrap().unwrap();
    assert_eq!(one(&second, "select a from t"), "1");
    assert_eq!(connection.label(), "In memory");
    let (_core, another) = crate::common::open_url(":memory:", |_| {});
    let session = another.open_session().recv_blocking().unwrap().unwrap();
    assert!(fetch(&session, "select a from t").is_err());

    // A path would be taken for the name of another database in memory.
    let files = if cfg!(windows) { "win32" } else { "unix" };
    let file = File::new("create table f (a)");
    let error = fetch(&second, &format!("attach '{}' as f", file.path)).unwrap_err();
    assert!(error.message.contains("vfs="), "{error}");
    setup(
        &second,
        &format!("attach 'file:{}?vfs={files}' as f", file.path),
    );
    assert_eq!(one(&second, "select count(*) from f.f"), "0");
}

#[test]
fn read_only_means_that() {
    let file = File::with("create table t (a)", |profile| {
        profile.params.read_only = true
    });
    let session = file.session();
    assert_eq!(one(&session, "select count(*) from t"), "0");
    for sql in [
        "insert into t values (1)",
        "pragma query_only = off",
        "pragma user_version = 3",
    ] {
        let error = fetch(&session, sql).unwrap_err();
        assert!(
            error.message.starts_with("This connection is read-only"),
            "{error}"
        );
    }
    // What gets by the check is stopped by SQLite.
    let own = File::new("create table t (a)");
    setup(&session, &format!("attach '{}' as own", own.path));
    assert!(fetch(&session, "explain insert into own.t values (1)").is_ok());
    assert!(!session.server().is_protected);
}

#[cfg(unix)]
#[test]
fn protected_files_open_for_reading_and_say_so() {
    use std::os::unix::fs::PermissionsExt as _;
    let protect = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let file = File::new("create table t (a); insert into t values (1)");
    protect(Path::new(&file.path), 0o444);
    let (_core, connection) = crate::common::open_url(&file.path, |_| {});
    assert!(connection.server().is_protected);
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    let error = fetch(&session, "insert into t values (1)").unwrap_err();
    assert!(error.message.contains("can't be written"), "{error}");

    // A log needs a folder that can be written, unless nobody changes the file.
    let file = File::new("pragma journal_mode = wal; create table t (a); insert into t values (1)");
    let folder = file.folder.path().to_owned();
    drop(file.connection);
    std::thread::sleep(std::time::Duration::from_millis(200));
    for name in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{name}", file.path));
    }
    protect(Path::new(&file.path), 0o444);
    protect(&folder, 0o555);
    let error = fails(&file.path);
    let (_core, connection) = crate::common::open_url(&file.path, |profile| {
        profile
            .params
            .options
            .insert("immutable".into(), "true".into());
        profile.params.read_only = true;
    });
    let rows = fetch(connection.metadata(), "select a from t")
        .unwrap()
        .len();
    protect(&folder, 0o755);
    assert!(error.message.contains("write-ahead log"), "{error}");
    assert_eq!(rows, 1);
}

#[test]
fn settings_hold_for_every_session() {
    let old = File::new("create table o (a); insert into o values (7)");
    let file = File::with("create table t (a)", |profile| {
        let options = &mut profile.params.options;
        options.insert("foreign_keys".into(), "off".into());
        options.insert("attach:old one".into(), old.path.clone());
    });
    for _ in 0..2 {
        let session = file.session();
        assert_eq!(one(&session, "pragma foreign_keys"), "0");
        assert_eq!(one(&session, "select a from \"old one\".o"), "7");
    }
    let schemas = all(
        file.connection.metadata(),
        "select name from pragma_database_list",
    );
    assert_eq!(schemas, [["main"], ["old one"]]);
    let usual = File::new("");
    assert_eq!(one(&usual.session(), "pragma foreign_keys"), "1");
}

#[test]
#[ignore = "only runs for the test below"]
fn another_process() {
    let Ok(path) = std::env::var("OTTERBASE_TEST_FILE") else {
        return;
    };
    let can_write = crate::other(Path::new(&path)).execute_batch("begin immediate");
    println!("can write: {}", can_write.is_ok());
}

/// The system drops all locks of a process on a file as soon as it closes that
/// file once, however it was opened. Another program could then write into the
/// middle of a transaction.
#[test]
fn looking_at_a_file_keeps_its_locks() {
    let file = File::new("create table t (a)");
    let writer = file.session();
    run(&writer, "begin immediate; insert into t values (1)");
    // Another process, as locks are shared within one.
    let is_locked = || {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "connecting::another_process",
                "--ignored",
                "--nocapture",
            ])
            .env("OTTERBASE_TEST_FILE", &file.path)
            .output();
        let text = String::from_utf8(output.unwrap().stdout).unwrap();
        assert!(text.contains("can write: "), "{text}");
        text.contains("can write: false")
    };
    assert!(is_locked());
    let path = Path::new(&file.path);
    file.session();
    assert!(is_locked(), "opening a session");
    assert_eq!(
        otterbase_core::driver::by_file(path).unwrap().id(),
        "sqlite"
    );
    assert!(is_locked(), "recognizing the file");
    assert!(otterbase_core::transfer::is_archive(path).unwrap());
    assert!(is_locked(), "recognizing a backup");
    assert!(otterbase_core::transfer::open_input(path).is_err());
    assert!(is_locked(), "reading it as a file with rows");
    run(&writer, "commit");
    assert!(!is_locked());
}

#[test]
fn notices_what_others_do_to_the_file() {
    use otterbase_core::driver::Outside;
    use std::time::Duration;
    for journal in ["delete", "wal"] {
        let file = File::new(&format!(
            "pragma journal_mode = {journal}; create table t (a)"
        ));
        let told = file.connection.watch().unwrap();
        let next = |wait: u64| {
            let deadline = std::time::Instant::now() + Duration::from_millis(wait);
            while std::time::Instant::now() < deadline {
                if let Ok(outside) = told.try_recv() {
                    return Some(outside);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            None
        };
        assert_eq!(next(1500), None);
        let other = file.other();
        other.execute_batch("insert into t values (1)").unwrap();
        let rows = Outside::Changed {
            tables: false,
            by_others: true,
        };
        assert_eq!(next(3000), Some(rows), "{journal}");
        other.execute_batch("create table u (b)").unwrap();
        let tables = Outside::Changed {
            tables: true,
            by_others: true,
        };
        assert_eq!(next(3000), Some(tables));
        // Our own changes aren't those of others.
        let session = file.session();
        run(&session, "insert into t values (2)");
        run(&session, "begin; insert into t values (2); commit");
        let own = next(2500);
        assert!(
            matches!(
                own,
                None | Some(Outside::Changed {
                    by_others: false,
                    ..
                })
            ),
            "{own:?}"
        );
        // Windows doesn't let anybody replace a file that is open.
        if cfg!(windows) {
            continue;
        }
        // Another file takes its place.
        let new = file.folder.path().join("new.db");
        std::fs::write(&new, "").unwrap();
        std::fs::rename(&new, &file.path).unwrap();
        assert_eq!(next(6000), Some(Outside::Gone(file.path.clone())));
    }
}

/// Needs the program `sqlite3`, and says so if there is none.
#[test]
fn the_program_of_sqlite_opens_the_same() {
    use std::{io::Write as _, process::Stdio};
    let file = File::new("create table t (a); insert into t values (1)");
    let run = |read_only: bool, sql: &str| {
        let client = file.connection.client(None, read_only).unwrap();
        let client = match client.recv_blocking().unwrap() {
            Ok(client) => client,
            Err(error) => {
                eprintln!("SKIPPED: {error}");
                return None;
            }
        };
        let mut program = std::process::Command::new(client.program);
        // Not what whoever runs the tests has set up.
        program
            .args(client.arguments)
            .env("HOME", file.folder.path());
        program
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut program = program.spawn().unwrap();
        program
            .stdin
            .take()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        let output = program.wait_with_output().unwrap();
        let both = [output.stdout, output.stderr].concat();
        Some(String::from_utf8(both).unwrap())
    };
    let sql = "pragma foreign_keys; insert into t values (2); select count(*) from t;";
    let Some(said) = run(false, sql) else { return };
    assert!(said.ends_with("1\n2\n"), "{said}");
    let said = run(true, "insert into t values (3); select count(*) from t;").unwrap();
    assert!(said.contains("readonly"), "{said}");
    // It doesn't make a new file either.
    std::fs::remove_file(&file.path).unwrap();
    run(false, "create table u (a);").unwrap();
    assert!(!std::path::Path::new(&file.path).exists());
}
