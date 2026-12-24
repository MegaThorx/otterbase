//! Backups with the real programs, each kind with each server. They are
//! skipped without those of `scripts/test-mysql-tools`.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use otterbase_core::{
    Connection, Session,
    catalog::ObjectName,
    transfer::{
        Backup, BackupFormat, Content, ErrorKind, IfExists, Restore, RestoreErrors, Running,
    },
};

use crate::{
    common::run,
    server::{Server, cell, each},
};

/// The folders of both kinds of programs.
pub fn programs() -> Vec<PathBuf> {
    let Some(folders) = std::env::var_os("OTTERBASE_TEST_MYSQL_TOOLS") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_MYSQL_TOOLS is not set");
        return Vec::new();
    };
    std::env::split_paths(&folders).collect()
}

fn backup(target: PathBuf, programs: &Path) -> Backup {
    Backup {
        format: BackupFormat::Sql,
        programs: Some(programs.to_owned()),
        ..Backup::new(target)
    }
}

fn restore(file: PathBuf, programs: &Path) -> Restore {
    Restore {
        on_error: RestoreErrors::Stop,
        programs: Some(programs.to_owned()),
        ..Restore::new(file)
    }
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap().flatten();
    let mut names: Vec<_> = entries
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// What this kind of programs can't write for this server.
fn is_foreign(server: &Server, programs: &Path) -> bool {
    !server.is_maria && programs.join("mariadb-dump").exists()
}

fn fill(session: &Session, is_foreign: bool) {
    let twice = match is_foreign {
        true => "int default 22",
        false => "int generated always as (length(t) * 2) stored",
    };
    let table = format!(
        "create table a (id int primary key auto_increment, t text, raw varbinary(20), \
         at timestamp(3) null, twice {twice})"
    );
    for sql in [
        &*table,
        "create table `B \"``*;` (id int, foreign key (id) references a (id))",
        "insert into a (t, raw, at) values ('x\\ty\\\\;\\n''🦦', x'00ff27', '2025-06-01 12:00:00.5'), \
         ('', '', null), (null, null, null)",
        "insert into `B \"``*;` values (1), (2)",
        "create view v as select t from a where id > 1",
        "create function f() returns int deterministic begin declare x int; set x = 7; return x; end",
        "create procedure p() begin select ';'; select 2; end",
        "create trigger tr before insert on a for each row set new.t = concat(new.t, '!')",
        "create event e on schedule every 1 day disable do delete from a where id = 99",
    ] {
        run(session, sql);
    }
}

/// Everything that has to come back.
fn sum(session: &Session) -> String {
    let sql = "select concat_ws('|', \
        (select group_concat(concat_ws(',', id, hex(t), hex(raw), at, twice) order by id) from a), \
        (select group_concat(id order by id) from `B \"``*;`), (select count(*) from v), f(), \
        (select count(*) from information_schema.routines where routine_schema = database()), \
        (select count(*) from information_schema.triggers where trigger_schema = database()), \
        (select count(*) from information_schema.events where event_schema = database()))";
    cell(session, sql)
}

fn empty(server: &Server) -> String {
    let database = cell(&server.session, "select database()");
    run(
        &server.session,
        &format!("drop database {database}; create database {database}; use {database}"),
    );
    database
}

fn done(job: Backup, connection: &Connection) -> u64 {
    let running: Running<u64> = job.start(connection.clone());
    running.result_blocking().unwrap_or_else(|e| panic!("{e}"))
}

#[cfg(unix)]
pub fn there_and_back(connection: &Connection, database: &str, folder: &Path, programs: &Path) {
    let file = folder.join("a.sql");
    let mut job = backup(file.clone(), programs);
    job.schemas = vec![database.to_owned()];
    job.create_database = true;
    job.clean = true;
    done(job, connection);
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("INSERT INTO `t`"), "{text}");
    let job = restore(file, programs);
    let problems = job.start(connection.clone()).result_blocking();
    assert_eq!(problems.unwrap(), [""; 0]);
}

#[test]
fn everything_comes_back() {
    let programs = programs();
    each("backup", |server| {
        for programs in &programs {
            eprintln!("with {}", programs.display());
            let session = &server.session;
            empty(server);
            fill(session, is_foreign(server, programs));
            let wanted = sum(session);
            let folder = tempfile::tempdir().unwrap();
            for (name, owners) in [("a.sql", true), ("b.sql.gz", false), ("c.sql.zst", true)] {
                let connection = server.open(|_| {});
                let file = folder.path().join(name);
                let job = Backup {
                    owners,
                    ..backup(file.clone(), programs)
                };
                assert!(done(job.clone(), &connection) > 100);
                let error = job.clone().start(connection.clone()).result_blocking();
                assert!(error.unwrap_err().message.contains("exists already"));
                let job = Backup {
                    if_exists: IfExists::Replace,
                    ..job
                };
                done(job, &connection);
                if name == "a.sql" {
                    let text = fs::read_to_string(&file).unwrap();
                    assert!(text.contains("DEFINER=`root`"));
                }
                empty(server);
                let connection = server.open(|_| {});
                let job = restore(file, programs);
                let problems = job.clone().start(connection.clone()).result_blocking();
                assert_eq!(problems.unwrap(), [""; 0], "{name}");
                assert_eq!(sum(session), wanted, "{name}");
                // It is there already, and the error says where.
                let error = job.clone().start(connection.clone()).result_blocking();
                let error = error.unwrap_err();
                assert!(error.message.starts_with("Line "), "{error}");
                assert!(error.message.contains("already exists"), "{error}");
                let job = Restore {
                    on_error: RestoreErrors::Skip,
                    ..job
                };
                let problems = job.start(connection.clone()).result_blocking().unwrap();
                assert!(problems.len() > 2, "{problems:?}");
                empty(server);
                fill(session, is_foreign(server, programs));
            }
            assert_eq!(names(folder.path()), ["a.sql", "b.sql.gz", "c.sql.zst"]);
        }
    });
}

#[test]
fn parts_of_a_backup() {
    let programs = programs();
    each("backup_parts", |server| {
        for programs in &programs {
            let session = &server.session;
            let database = empty(server);
            fill(session, is_foreign(server, programs));
            let connection = server.open(|_| {});
            let folder = tempfile::tempdir().unwrap();
            let text = |change: &dyn Fn(&mut Backup)| {
                let mut job = backup(folder.path().join("x.sql"), programs);
                job.if_exists = IfExists::Replace;
                change(&mut job);
                done(job.clone(), &connection);
                fs::read_to_string(job.target).unwrap()
            };
            let a = || ObjectName::new(&database, "a");
            let all = text(&|_| {});
            assert!(!all.contains("DROP TABLE") && !all.contains("USE `"));
            assert!(text(&|job| job.clean = true).contains("DROP TABLE IF EXISTS `a`"));
            assert!(text(&|job| job.create_database = true).contains("CREATE DATABASE"));
            let named = text(&|job| job.inserts = true);
            assert!(
                named.contains("INSERT INTO `a` (`id`, `t`, `raw`, `at`"),
                "{named}"
            );
            let only = text(&|job| job.tables = vec![a()]);
            assert!(only.contains("CREATE TABLE `a`") && !only.contains("PROCEDURE"));
            assert!(!only.contains("*;"));
            let definitions = text(&|job| job.content = Content::Definitions);
            assert!(definitions.contains("PROCEDURE") && !definitions.contains("INSERT INTO"));
            let rows = text(&|job| job.content = Content::Rows);
            assert!(rows.contains("INSERT INTO `a`") && !rows.contains("CREATE TABLE"));
            let without = text(&|job| job.exclude_tables = vec![a()]);
            assert!(!without.contains("CREATE TABLE `a`"));

            // The view needs the table, whichever of them comes first.
            let empty_one = text(&|job| job.exclude_rows = vec![a()]);
            assert!(empty_one.contains("CREATE TABLE `a`"));
            assert!(!empty_one.contains("INSERT INTO `a`"));
            assert!(empty_one.contains("INSERT INTO `B"));
            empty(server);
            let file = folder.path().join("x.sql");
            restore(file, programs)
                .start(server.open(|_| {}))
                .result_blocking()
                .unwrap();
            assert_eq!(cell(session, "select count(*) from a"), "0");
            assert_eq!(cell(session, "select count(*) from v"), "0");

            if is_foreign(server, programs) {
                run(
                    session,
                    "create table g (a int, b int generated always as (a + 1))",
                );
                let job = backup(folder.path().join("y.sql"), programs);
                let error = job.start(connection.clone()).result_blocking().unwrap_err();
                assert!(error.message.contains("has a generated column"), "{error}");
            }

            // A missing table is an error, not an empty backup.
            let mut job = backup(folder.path().join("y.sql"), programs);
            job.tables = vec![ObjectName::new(&database, "missing%")];
            let error = job.start(connection.clone()).result_blocking().unwrap_err();
            assert_eq!(error.kind, ErrorKind::Program);
            assert!(error.message.contains("missing"), "{error}");
            assert_eq!(names(folder.path()), ["x.sql"]);
        }
    });
}

#[test]
fn several_databases() {
    let programs = programs();
    each("backup_many", |server| {
        for programs in &programs {
            let session = &server.session;
            let database = empty(server);
            run(
                session,
                "drop database if exists otter_backup_other; create database otter_backup_other; \
                 create table otter_backup_other.x (id int); \
                 insert into otter_backup_other.x values (5); create table y (id int)",
            );
            let folder = tempfile::tempdir().unwrap();
            let file = folder.path().join("a.sql");
            // It doesn't need a database of its own.
            let connection = server.open(|profile| profile.params.database.clear());
            let mut job = backup(file.clone(), programs);
            job.schemas = vec![database.clone(), "otter_backup_other".into()];
            job.exclude_rows = vec![ObjectName::new("otter_backup_other", "x")];
            done(job, &connection);
            run(session, "drop database otter_backup_other; drop table y");
            let job = restore(file, programs);
            job.start(connection).result_blocking().unwrap();
            let count = cell(session, "select count(*) from otter_backup_other.x");
            assert_eq!(
                (&*count, &*cell(session, "select count(*) from y")),
                ("0", "0")
            );
            run(session, "drop database otter_backup_other");
        }
    });
}

#[test]
fn a_script_can_not_run_programs() {
    let programs = programs();
    each("backup_evil", |server| {
        for programs in &programs {
            let folder = tempfile::tempdir().unwrap();
            let (file, mark) = (folder.path().join("a.sql"), folder.path().join("mark"));
            for command in ["\\! touch", "system touch", "\\o", "tee", "\\T"] {
                let text = format!("select 1;\n{command} {}\nselect 2;\n", mark.display());
                fs::write(&file, text).unwrap();
                let job = restore(file.clone(), programs);
                let error = job.start(server.open(|_| {})).result_blocking();
                assert!(error.is_err(), "{command}");
                assert!(!mark.exists(), "{command}");
            }
            fs::write(
                &file,
                "load data local infile '/etc/hostname' into table t;\n",
            )
            .unwrap();
            run(&server.session, "create table if not exists t (a text)");
            let job = restore(file, programs);
            assert!(job.start(server.open(|_| {})).result_blocking().is_err());
            assert_eq!(cell(&server.session, "select count(*) from t"), "0");
        }
    });
}

#[test]
fn what_is_refused() {
    let programs = programs();
    each("backup_no", |server| {
        for programs in &programs {
            run(&server.session, "create table if not exists t (a int)");
            let folder = tempfile::tempdir().unwrap();
            let file = folder.path().join("a.sql");
            let reader = server.open(|profile| profile.params.read_only = true);
            done(backup(file.clone(), programs), &reader);
            let error = restore(file.clone(), programs)
                .start(reader)
                .result_blocking();
            assert_eq!(error.unwrap_err().kind, ErrorKind::Refused);
            let connection = server.open(|_| {});
            let mut job = restore(file, programs);
            job.on_error = RestoreErrors::TakeBack;
            let error = job.start(connection.clone()).result_blocking();
            assert!(error.unwrap_err().message.contains("all or nothing"));
            let mut job = backup(folder.path().join("b"), programs);
            job.format = BackupFormat::Custom;
            let error = job.start(connection.clone()).result_blocking();
            assert!(error.unwrap_err().message.contains("SQL scripts"));

            // A lock keeps it waiting until it is cancelled.
            run(&server.session, "lock tables t write");
            let job = backup(folder.path().join("c.sql"), programs);
            let running = job.start(connection);
            std::thread::sleep(Duration::from_millis(700));
            running.cancel();
            let error = running.result_blocking().unwrap_err();
            assert_eq!(error.kind, ErrorKind::Cancelled, "{error}");
            assert_eq!(names(folder.path()), ["a.sql"]);
            run(&server.session, "unlock tables");
        }
    });
}
