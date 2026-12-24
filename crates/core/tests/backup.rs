//! Backups with the real programs. They are skipped if none are installed.

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use common::{fetch, open, open_url, open_with, run, test_conn};
use otterbase_core::{
    Connection, ConnectionProfile, Core, Credentials, Password, Question, Session, SshSettings,
    catalog::ObjectName,
    parse_url,
    transfer::{
        Backup, BackupFormat, Content, ErrorKind, IfExists, Restore, RestoreErrors, Running,
    },
    transport::askpass,
};

fn session(connection: &Connection) -> Session {
    connection.open_session().recv_blocking().unwrap().unwrap()
}

fn has_programs(connection: &Connection) -> bool {
    let tools = connection.driver().backup_tools().unwrap();
    match tools.find(connection.server().major, None) {
        Ok(_) => true,
        Err(error) => {
            eprintln!("SKIPPED: {error}");
            false
        }
    }
}

fn fill(session: &Session, schema: &str, rows: u32) {
    run(
        session,
        &format!(
            "drop schema if exists {schema} cascade; create schema {schema}; \
             create table {schema}.a (id int primary key, t text); \
             create table {schema}.\"B \"\"*;\" (id int references {schema}.a, t text); \
             create view {schema}.v as select ';' as x from {schema}.a; \
             create function {schema}.f() returns int language sql as $$ select 1; $$; \
             insert into {schema}.a select n, E'x\\ty\\\\.\\n;' || n \
             from generate_series(1, {rows}) n; \
             insert into {schema}.\"B \"\"*;\" values (1, null), (2, '')"
        ),
    );
}

fn sum(session: &Session, schema: &str) -> Vec<Option<String>> {
    let sql = format!(
        "select (select md5(string_agg(a::text, '' order by id)) from {schema}.a), \
         (select md5(string_agg(b::text, '' order by id)) from {schema}.\"B \"\"*;\" b), \
         (select count(*)::text from {schema}.v), {schema}.f()::text"
    );
    let rows = fetch(session, &sql).unwrap();
    let row = rows.iter().next().unwrap();
    (0..4).map(|ix| row.string(ix)).collect()
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap().flatten();
    let mut names: Vec<_> = entries
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Backs a schema up, removes it, and brings it back.
fn there_and_back(connection: &Connection, schema: &str, format: BackupFormat, jobs: u32) {
    let session = session(connection);
    fill(&session, schema, 1000);
    let wanted = sum(&session, schema);
    let folder = tempfile::tempdir().unwrap();
    let mut backup = Backup::new(folder.path().join("the backup"));
    backup.format = format;
    backup.jobs = jobs;
    backup.schemas = vec![schema.into()];
    let size = backup.clone().start(connection.clone()).result_blocking();
    assert!(size.unwrap() > 100);
    assert_eq!(names(folder.path()), ["the backup"]);
    let error = backup.clone().start(connection.clone()).result_blocking();
    assert!(error.unwrap_err().message.contains("exists already"));
    backup.if_exists = IfExists::Replace;
    backup.start(connection.clone()).result_blocking().unwrap();
    assert_eq!(names(folder.path()), ["the backup"]);

    run(&session, &format!("drop schema {schema} cascade"));
    let mut restore = Restore::new(folder.path().join("the backup"));
    restore.jobs = jobs;
    if jobs > 1 {
        restore.on_error = RestoreErrors::Stop;
    }
    let problems = restore.clone().start(connection.clone()).result_blocking();
    assert_eq!(problems.unwrap(), [""; 0]);
    assert_eq!(sum(&session, schema), wanted);

    // It is all there already, and nothing changes.
    let error = restore.start(connection.clone()).result_blocking();
    let error = error.unwrap_err();
    assert!(error.message.contains("already exists"), "{error}");
    assert_eq!(sum(&session, schema), wanted);
    run(&session, &format!("drop schema {schema} cascade"));
}

#[test]
fn every_format_comes_back() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    if !has_programs(&connection) {
        return;
    }
    there_and_back(&connection, "backup_custom", BackupFormat::Custom, 1);
    there_and_back(&connection, "backup_folder", BackupFormat::Directory, 3);
    there_and_back(&connection, "backup_tar", BackupFormat::Tar, 1);
    there_and_back(&connection, "backup_sql", BackupFormat::Sql, 1);
}

#[test]
fn parts_of_a_backup() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    if !has_programs(&connection) {
        return;
    }
    let session = session(&connection);
    fill(&session, "backup_parts", 10);
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a");
    let mut backup = Backup::new(file.clone());
    backup.tables = vec![
        ObjectName::new("backup_parts", "a"),
        ObjectName::new("backup_parts", "B \"*;"),
    ];
    backup.start(connection.clone()).result_blocking().unwrap();
    let tools = connection.driver().backup_tools().unwrap();
    let contents = {
        let file = file.clone();
        Running::start(move |control| tools.contents(&file, None, control))
    };
    let archive = contents.result_blocking().unwrap();
    let find = |kind: &str, name: &str| {
        let mut items = archive.items.iter();
        let item = items.find(|item| item.kind == kind && item.name == name);
        item.unwrap_or_else(|| panic!("{kind} {name}: {archive:#?}"))
            .id
    };
    let items = vec![find("TABLE", "a"), find("TABLE DATA", "a")];
    find("TABLE", "B \"*;");
    run(
        &session,
        "drop schema backup_parts cascade; create schema backup_parts",
    );
    let mut restore = Restore::new(file.clone());
    restore.items = Some(items);
    let statements = restore.statements(&archive, connection.dialect());
    assert_eq!(statements.len(), 2, "{statements:?}");
    restore.start(connection.clone()).result_blocking().unwrap();
    let rows = "select count(*)::text, to_regclass('backup_parts.\"B \"\"*;\"')::text \
                from backup_parts.a";
    let rows = fetch(&session, rows).unwrap();
    let row = rows.iter().next().unwrap();
    assert_eq!((row.get(0), row.get(1)), (Some("10"), None));

    // A missing table is an error, not an empty backup.
    let mut backup = Backup::new(folder.path().join("b"));
    backup.tables = vec![ObjectName::new("backup_parts", "*")];
    let error = backup.start(connection.clone()).result_blocking();
    let error = error.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Program);
    assert!(error.message.contains("no matching tables"), "{error}");
    assert_eq!(names(folder.path()), ["a"]);

    let (_core, reader) = open(|profile| profile.params.read_only = true).unwrap();
    let error = Restore::new(file).start(reader.clone()).result_blocking();
    assert_eq!(error.unwrap_err().kind, ErrorKind::Refused);
    let mut backup = Backup::new(folder.path().join("c"));
    backup.schemas = vec!["backup_parts".into()];
    backup.content = Content::Definitions;
    backup.start(reader).result_blocking().unwrap();
    run(&session, "drop schema backup_parts cascade");
}

#[test]
fn a_cancelled_backup_leaves_nothing() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    if !has_programs(&connection) {
        return;
    }
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists backup_cancel cascade; create schema backup_cancel; \
         create table backup_cancel.a (id int); begin; lock table backup_cancel.a",
    );
    for format in [BackupFormat::Custom, BackupFormat::Directory] {
        let folder = tempfile::tempdir().unwrap();
        let mut backup = Backup::new(folder.path().join("a"));
        backup.format = format;
        backup.schemas = vec!["backup_cancel".into()];
        // It waits for the lock.
        let running = backup.start(connection.clone());
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(names(folder.path()).len(), 1);
        running.cancel();
        let error = running.result_blocking().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(names(folder.path()), [""; 0]);
    }
    run(&session, "rollback; drop schema backup_cancel cascade");
}

#[test]
fn encrypted_with_a_password() {
    let Some(servers) = test_conn() else { return };
    let ca = servers.join("ca.crt");
    let url = format!(
        "postgres://postgres:postgres@localhost:55441/postgres?sslmode=verify-full&sslrootcert={}",
        ca.display()
    );
    let (_core, connection) = open_url(&url, |_| {});
    if !has_programs(&connection) {
        return;
    }
    assert!(connection.server().encryption.is_some());
    let session = session(&connection);
    run(&session, "grant create on database postgres to scram_user");
    let mut profile = connection.profile().clone();
    profile.params.user = "scram_user".into();
    let core = Core::new().unwrap();
    let credentials = Credentials::password(Some(Password::new("otter")));
    let connection = core.open(&profile, credentials).recv_blocking().unwrap();
    there_and_back(
        &connection.unwrap(),
        "backup_tls",
        BackupFormat::Directory,
        2,
    );
    run(
        &session,
        "revoke create on database postgres from scram_user",
    );
}

#[test]
fn through_a_tunnel() {
    if std::env::var_os("OTTERBASE_TEST_WINE").is_some() {
        return eprintln!("SKIPPED: Wine has no ssh");
    }
    let Some(servers) = test_conn() else { return };
    askpass::set_helper(PathBuf::from(env!("CARGO_BIN_EXE_otterbase-askpass")));
    let folder = tempfile::tempdir().unwrap();
    let config = format!(
        "Host front\n HostName 127.0.0.1\n Port 55422\nHost *\n User otter\n \
         UserKnownHostsFile {}\n GlobalKnownHostsFile /dev/null\n IdentitiesOnly yes\n \
         IdentityAgent none\n UpdateHostKeys no\n IdentityFile {}/id\n",
        folder.path().join("known_hosts").display(),
        servers.display(),
    );
    fs::write(folder.path().join("config"), config).unwrap();
    let url = "postgres://postgres@localhost/postgres?sslmode=disable";
    let mut profile = ConnectionProfile::new(parse_url(url).unwrap().0);
    profile.params.ssh = Some(SshSettings {
        host: "front".into(),
        config_file: Some(folder.path().join("config").display().to_string()),
        ..SshSettings::default()
    });
    let core = Core::new().unwrap();
    let connection = open_with(&core, &profile, Credentials::default(), |prompt| {
        if matches!(prompt.question, Question::HostKey { .. }) {
            prompt.accept();
        }
    });
    let connection = connection.unwrap();
    if has_programs(&connection) {
        there_and_back(&connection, "backup_ssh", BackupFormat::Custom, 1);
    }
}
