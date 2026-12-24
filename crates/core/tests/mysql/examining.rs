//! Reading statements without running them.

use std::time::{Duration, Instant};

use otterbase_core::{QueryError, Session};

use crate::{
    common::{fetch, run},
    server::{Server, cell, each},
};

fn examine(session: &Session, sql: &str) -> Option<Result<(), QueryError>> {
    session.examine(sql).recv_blocking().unwrap()
}

fn fill(server: &Server) {
    run(
        &server.session,
        "create table t (id int primary key auto_increment, a int, b varchar(10));
         create table log (x int);
         insert into t (a) values (1), (2);",
    );
    for sql in [
        "create function seen(a int) returns int deterministic modifies sql data \
         begin insert into log values (a); return a; end",
        "create view harmless as select upper(b) b, round(a) a from t",
        "create view nasty as select round(1.5, seen(1)) x",
        "create view behind as select x from nasty",
        "create trigger tr before insert on t for each row \
         set new.a = round(1.5, seen(9))",
    ] {
        run(&server.session, sql);
    }
}

fn state(server: &Server) -> String {
    let next = "(select auto_increment from information_schema.tables \
                 where table_schema = database() and table_name = 't')";
    let sql = format!(
        "select concat_ws(' ', (select count(*) from log), (select count(*) from t), \
         (select sum(a) from t), {next})"
    );
    cell(&server.session, &sql)
}

#[test]
fn reads_without_running() {
    each("examine", |server| {
        fill(server);
        let before = state(server);
        let connection = server.open(|_| ());
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        for sql in [
            "insert into t (a) values (5)",
            "insert into t (a, b) values (?, ?) on duplicate key update a = values(a)",
            "insert into t () values ()",
            "replace into t (id, a) values (1, 7)",
            "update t set a = 7, b = upper(b) where id > ?",
            "delete from t",
            "select * from t where a = ? limit ?",
            "select h.a, (select max(id) from t) from harmless h",
            "with x (n) as (select 1) select n from x",
            "values row(1, 2)",
            "table t",
            "select 1",
            "select a.a, b.b from t a join t b using (id) group by a.a, b.b",
        ] {
            let answer = examine(&session, sql);
            let is_other = server.is_maria && ["values row(1, 2)", "table t"].contains(&sql);
            assert!(answer.is_some(), "{sql}");
            assert_eq!(answer.unwrap().is_err(), is_other, "{sql}");
        }
        assert_eq!(state(server), before);
        // A session that has read many statements still works.
        assert_eq!(cell(&session, "select 6 * 7"), "42");
        // Nothing stays locked.
        run(&server.session, "alter table t add c int");
    });
}

/// Both servers work some values out while they read a statement.
#[test]
fn leaves_out_what_would_have_an_effect() {
    each("examine_not", |server| {
        fill(server);
        let before = state(server);
        let connection = server.open(|_| ());
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        run(&session, "set @seen = 1");
        let started = Instant::now();
        for sql in [
            "select round(1.5, seen(1))",
            "select round(1.5, `seen` (1))",
            "select round(1.5, SEEN(1))",
            &format!(
                "select round(1.5, {}.seen(1))",
                cell(&session, "select database()")
            ),
            "select round(1.5, sleep(3))",
            "select round(1.5, sleep (3))",
            "select round(1.5, @seen := 5)",
            "select round(1.5, last_insert_id(5))",
            "select round(1.5, get_lock('examine', 0))",
            "select round(1.5, benchmark(1000000000, 1 + 1))",
            "select /*!50000 round(1.5, sleep(3)), */ 1",
            "select * from nasty",
            "select * from behind",
            "select id into @seen from t limit 1",
            "call nothing()",
            "drop table log",
            "truncate t",
            "set @seen = 2",
        ] {
            assert!(examine(&session, sql).is_none(), "{sql}");
        }
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(state(server), before);
        assert_eq!(cell(&session, "select @seen"), "1");
        assert_eq!(cell(&session, "select is_free_lock('examine')"), "1");
    });
}

#[test]
fn says_where_the_mistake_is() {
    each("examine_places", |server| {
        fill(server);
        let connection = server.open(|_| ());
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        let dialect = connection.dialect();
        for (sql, code, place, message) in [
            ("select 'é', a frm t", "1064", "t", "Syntax error."),
            (
                "select a from t where",
                "1064",
                "",
                "Syntax error: the statement isn't complete.",
            ),
            (
                "select totl(a) from t",
                "1305",
                "totl(a) from t",
                "does not exist",
            ),
            (
                "select upper(b, 1) from t",
                "1582",
                "upper",
                "Incorrect parameter count",
            ),
            (
                "select a from t where max(a) = 1",
                "1111",
                "max",
                "Invalid use of group function",
            ),
        ] {
            let error = examine(&session, sql).unwrap().unwrap_err();
            assert_eq!(error.code.as_deref(), Some(code), "{sql}");
            if let Some(offset) = error.offset {
                assert!(sql[offset..].starts_with(place), "{sql}: {offset}");
            }
            assert_eq!(error.offset.is_none(), code == "1111", "{sql}");
            let said = dialect.certain_mistake(&error).unwrap();
            assert!(said.contains(message), "{said}");
        }
        // A table that is only there for one session is no mistake.
        let error = examine(&session, "select * from nowhere")
            .unwrap()
            .unwrap_err();
        assert_eq!(dialect.certain_mistake(&error), None);
        // Only one at a time.
        let two = examine(&session, "select 1; delete from t").unwrap();
        assert!(two.is_err());
    });
}

/// While somebody else changes a table, nobody waits long.
#[test]
fn does_not_wait_for_locks() {
    each("examine_locked", |server| {
        fill(server);
        let connection = server.open(|_| ());
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        let settings = connection.dialect().examining_settings().unwrap();
        fetch(&session, settings).unwrap();
        run(&server.session, "lock tables t write");
        let started = Instant::now();
        let _ = examine(&session, "select * from t");
        assert!(started.elapsed() < Duration::from_secs(5));
        run(&server.session, "unlock tables");
        assert_eq!(examine(&session, "select * from t"), Some(Ok(())));
    });
}
