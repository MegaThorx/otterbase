use std::time::{Duration, Instant};

use otterbase_core::{Origin, QueryEvent, Request, Session, TransactionState, dialect::Isolation};

use crate::{
    cell,
    common::{events, fetch, run},
    done, each, series, until_paused,
};

const PAGE: usize = 1000;

fn finished(events: &[QueryEvent]) -> bool {
    matches!(events.last(), Some(QueryEvent::Finished { .. }))
}

fn failure(events: &[QueryEvent]) -> &otterbase_core::QueryError {
    match events.last() {
        Some(QueryEvent::Failed(error)) => error,
        other => panic!("{other:?}"),
    }
}

/// Memory in use by this process, in kilobytes.
fn memory() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|line| line.starts_with("RssAnon:"));
    line.and_then(|line| line.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

#[test]
fn pages_through_a_million_rows_without_holding_them() {
    each("million", |server| {
        let session = &server.session;
        run(
            session,
            &format!(
                "create table t (a int primary key, note varchar(200)) engine=InnoDB; \
                 insert into t select a, repeat('x', 200) from ({}) s",
                series(1_000_000)
            ),
        );
        let started = Instant::now();
        let query = session.execute("select * from t", PAGE);
        assert_eq!(until_paused(&query), PAGE);
        let first_page = started.elapsed();
        // The server waits, so it can't have sent more than fits the buffers.
        std::thread::sleep(Duration::from_millis(300));
        let before = memory();
        let (mut rows, mut most) = (PAGE, 0);
        let events = query.events();
        query.fetch_more();
        while let Ok(event) = events.recv_blocking() {
            match event {
                QueryEvent::Rows(batch) => {
                    rows += batch.rows();
                    most = most.max(memory());
                }
                QueryEvent::Paused => query.fetch_more(),
                QueryEvent::Failed(error) => panic!("{error}"),
                _ => {}
            }
        }
        assert_eq!(rows, 1_000_000);
        let grown = most.saturating_sub(before);
        println!(
            "first page after {first_page:?}, all after {:?}, memory grew by {grown} kB",
            started.elapsed()
        );
        // The rows are 200 MB. Other tests run in the same process.
        assert!(grown < 60_000, "{grown} kB");

        // One page needs no more than that of a huge table, however it ends.
        let query = session.execute("select * from t", PAGE);
        until_paused(&query);
        let started = Instant::now();
        query.finish();
        assert_eq!(cell(session, "select 1"), "1");
        println!("gave up on the rest within {:?}", started.elapsed());
        assert!(started.elapsed() < Duration::from_secs(5));
    });
}

#[test]
fn a_late_cancel_never_hits_the_next_query() {
    each("race", |server| {
        let session = &server.session;
        run(session, &format!("create table t as {}", series(1000)));
        let mut stopped = 0;
        for round in 0..300 {
            // Between far too early and far too late.
            let query = session.execute("select a, sleep(0.00001) from t limit 20", PAGE);
            std::thread::sleep(Duration::from_micros(round % 100 * 25));
            query.cancel();
            let next = session.execute("select count(*) from t", PAGE);
            let ended = events(&next);
            assert!(finished(&ended), "round {round}: {ended:?}");
            let own = events(&query);
            stopped += usize::from(!finished(&own));
        }
        println!("{stopped} of 300 were stopped");
        assert!(!session.is_closed());
        assert!(stopped > 0);
    });
}

#[test]
fn a_cancel_after_the_end_does_nothing() {
    each("after_the_end", |server| {
        for round in 0..100 {
            let query = server.session.execute("select 1", PAGE);
            assert!(finished(&events(&query)), "{round}");
            query.cancel();
            assert_eq!(cell(&server.session, "select 2"), "2");
        }
    });
}

#[test]
fn cancels_quickly() {
    each("quickly", |server| {
        let session = &server.session;
        run(session, &format!("create table t as {}", series(10_000)));
        let query = session.execute(
            "select count(*) from t a, t b, t c where a.a + b.a + c.a = 7",
            PAGE,
        );
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        query.cancel();
        let events = events(&query);
        assert_eq!(failure(&events).code.as_deref(), Some("1317"), "{events:?}");
        println!("cancelled within {:?}", started.elapsed());
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(cell(session, "select 1"), "1");
    });
}

#[test]
fn cancels_while_paused() {
    each("paused", |server| {
        let session = &server.session;
        run(session, &format!("create table t as {}", series(1_000_000)));
        for _ in 0..20 {
            let query = session.execute("select a, repeat('x', 1000) from t", PAGE);
            assert_eq!(until_paused(&query), PAGE);
            let started = Instant::now();
            query.cancel();
            failure(&events(&query));
            assert_eq!(cell(session, "select 3"), "3");
            assert!(started.elapsed() < Duration::from_secs(5));
        }
        // Dropping it is the same.
        let query = session.execute("select a, repeat('x', 1000) from t", PAGE);
        until_paused(&query);
        drop(query);
        assert_eq!(cell(session, "select 3"), "3");
    });
}

#[test]
fn finishing_keeps_an_open_transaction_usable() {
    each("finish_tx", |server| {
        let session = &server.session;
        run(session, &format!("create table t as {}", series(10_000)));
        run(session, "begin; update t set a = 0 where a = 1");
        let query = session.execute("select a, repeat('x', 1000) from t", PAGE);
        until_paused(&query);
        query.finish();
        let events = events(&query);
        let summary = done(&events)[0];
        // Nothing is stopped inside a transaction, so all rows are counted.
        assert_eq!((summary.rows, summary.cut_off), (10_000, Some(1000)));
        assert_eq!(session.transaction(), TransactionState::Open);
        assert_eq!(cell(session, "select count(*) from t where a = 0"), "1");
        run(session, "rollback");
        assert_eq!(cell(session, "select count(*) from t where a = 0"), "0");
    });
}

/// Stopping such a query would take back what the function has written, or
/// leave half of it behind where nothing can be taken back.
#[test]
fn a_query_whose_function_writes_is_never_stopped_halfway() {
    each("writes", |server| {
        let session = &server.session;
        run(session, &format!("create table t as {}", series(10_000)));
        for engine in ["InnoDB", "MyISAM"] {
            run(
                session,
                &format!(
                    "drop table if exists kept; drop function if exists keep; \
                     create table kept (a int) engine={engine}; \
                     create function keep(x int) returns int modifies sql data \
                     begin insert into kept values (x); return x; end; \
                     create or replace view behind as select keep(a) a from t; \
                     create or replace view further as select a from behind"
                ),
            );
            for sql in [
                "select keep(a), repeat('x', 5000) from t",
                "select a, repeat('x', 5000) from behind",
                "select a, repeat('x', 5000) from further",
            ] {
                run(session, "delete from kept");
                let query = session.execute(sql, PAGE);
                until_paused(&query);
                query.finish();
                let events = events(&query);
                assert!(finished(&events), "{events:?}");
                let kept = cell(session, "select count(*) from kept");
                assert_eq!(kept, "10000", "{engine}: {sql}");
                assert_eq!(done(&events)[0].rows, 10_000);

                // The same if another statement waits.
                run(session, "delete from kept");
                run(session, &format!("{sql}; select 1"));
                let kept = cell(session, "select count(*) from kept");
                assert_eq!(kept, "10000", "{engine}: {sql}");
            }
        }
    });
}

#[test]
fn a_long_result_does_not_hold_up_the_statements_after_it() {
    each("several", |server| {
        run(
            &server.session,
            &format!("create table t as {}", series(1_000_000)),
        );
        let started = Instant::now();
        let sql =
            "select a, repeat('x', 1000) from t; select a, repeat('x', 1000) from t; select 1";
        let events = events(&server.session.execute(sql, PAGE));
        assert!(finished(&events), "{:?}", events.last());
        let cut: Vec<_> = done(&events).iter().map(|done| done.cut_off).collect();
        assert_eq!(cut, [Some(1000), Some(1000), None]);
        println!("cut two results short within {:?}", started.elapsed());
    });
}

#[test]
fn a_procedure_returns_several_results() {
    each("procedure", |server| {
        let session = &server.session;
        run(
            session,
            "create table t (a int);
             delimiter //
             create procedure p() begin
               select 1 as one; insert into t values (1), (2); select a as two from t;
             end//
             create procedure broken() begin select 1; select * from missing; end//
             delimiter ;",
        );
        let results = events(&session.execute("call p(); select 3", PAGE));
        let columns: Vec<_> = results
            .iter()
            .filter_map(|event| match event {
                QueryEvent::Columns(columns) => Some(columns[0].name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(columns, ["one", "two", "3"]);
        assert_eq!(done(&results).len(), 2);

        let results = events(&session.execute("call broken()", PAGE));
        assert_eq!(failure(&results).code.as_deref(), Some("1146"));
        assert_eq!(cell(session, "select 4"), "4");
    });
}

#[test]
fn knows_the_transaction_state() {
    each("state", |server| {
        let session = &server.session;
        use TransactionState::{None, Open};
        run(session, "create table t (a int primary key) engine=InnoDB");
        let steps = [
            ("select * from t", None),
            ("begin", Open),
            ("insert into t values (1)", Open),
            // An error doesn't end a transaction …
            ("insert into t values (1)", Open),
            ("selct", Open),
            // … but a definition commits it.
            ("create table u (a int)", None),
            ("start transaction", Open),
            ("rollback", None),
            ("set autocommit = 0", None),
            ("select * from t", Open),
            ("commit", None),
            ("insert into t values (2)", Open),
            ("set autocommit = 1", None),
        ];
        for (sql, state) in steps {
            let _ = fetch(session, sql);
            assert_eq!(session.transaction(), state, "{sql}");
        }
        assert_eq!(cell(session, "select count(*) from t"), "2");
    });
}

#[test]
fn a_deadlock_ends_the_transaction() {
    each("deadlock", |server| {
        let one = &server.session;
        let two = server.open(|_| {}).open_session();
        let two = two.recv_blocking().unwrap().unwrap();
        run(
            one,
            "create table t (a int primary key, b int) engine=InnoDB; \
             insert into t values (1, 0), (2, 0), (3, 0)",
        );
        run(one, "begin; update t set b = 1 where a = 1");
        // The one that changed less is given up.
        run(&two, "begin; update t set b = 2 where a in (2, 3)");
        let waiting = one.execute("update t set b = 1 where a = 2", PAGE);
        std::thread::sleep(Duration::from_millis(200));
        let second = events(&two.execute("update t set b = 2 where a = 1", PAGE));
        let first = events(&waiting);
        let (loser, events) = match finished(&second) {
            true => (one, first),
            false => (&two, second),
        };
        assert_eq!(failure(&events).code.as_deref(), Some("1213"));
        assert_eq!(loser.transaction(), TransactionState::None);
    });
}

fn begin(session: &Session, sql: &str, isolation: Isolation) -> Vec<QueryEvent> {
    events(&session.run(Request {
        sql: sql.to_owned(),
        origin: Origin::User,
        page: PAGE,
        begin: Some(session.driver().dialect().begin(isolation)),
    }))
}

#[test]
fn begins_a_transaction_only_where_one_is_missing() {
    each("begin", |server| {
        let writable = &server.session;
        run(writable, "create table t (a int) engine=InnoDB");
        let read_only = server
            .open(|profile| profile.params.read_only = true)
            .open_session();
        let read_only = read_only.recv_blocking().unwrap().unwrap();
        // The level must reach the transaction, even if the session is made
        // read-only again right before.
        for session in [writable, &read_only] {
            begin(session, "select * from t", Isolation::Serializable);
            assert_eq!(session.transaction(), TransactionState::Open);
            let level = "select trx_isolation_level from information_schema.innodb_trx \
                         where trx_mysql_thread_id = connection_id()";
            // The server refreshes this list only now and then.
            run(session, "select sleep(0.2)");
            assert_eq!(cell(session, level), "SERIALIZABLE");
            begin(session, "rollback", Isolation::Default);
            assert_eq!(session.transaction(), TransactionState::None);
        }
        let events = begin(
            writable,
            "insert into t values (1); commit; insert into t values (2)",
            Isolation::Default,
        );
        assert_eq!(done(&events).len(), 3);
        assert_eq!(writable.transaction(), TransactionState::Open);
        run(writable, "rollback");
        assert_eq!(cell(writable, "select count(*) from t"), "1");
    });
}

#[test]
fn reports_notices_tags_and_error_places() {
    each("reports", |server| {
        let session = &server.session;
        run(session, "create table t (a int primary key)");
        let sql =
            "insert into t values (1);\n insert ignore into t values (1), (2);\nselect b from t";
        let events = events(&session.execute(sql, PAGE));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, QueryEvent::Notice(notice)
                if notice.severity == "WARNING" && notice.message.contains("(1062)"))),
            "{events:?}"
        );
        let done = done(&events);
        assert_eq!((done[0].rows, done[1].rows), (1, 1));
        assert!(done[1].tag.as_ref().unwrap().contains("Duplicates: 1"));
        assert_eq!(
            &sql[done[1].range.clone()],
            "insert ignore into t values (1), (2)"
        );
        let error = failure(&events);
        assert_eq!(error.code.as_deref(), Some("1054"));
        assert!(
            error
                .message
                .starts_with("ERROR 1054 (42S22): Unknown column 'b'")
        );
        assert_eq!(error.offset, sql.rfind("b from t"));

        let sql = "select 1;\n\n-- é\nselect 'ž'\n frm t";
        let error = fetch(session, sql).unwrap_err();
        assert_eq!(
            error.offset,
            sql.find("t").and(sql.rfind(" t")).map(|at| at + 1),
            "{error}"
        );
        // The user can still ask for the warnings.
        let rows = fetch(session, "select 'x' + 1; show warnings").unwrap();
        assert_eq!(rows.len(), 1);
    });
}

#[test]
fn comments_for_other_versions_are_no_mistake() {
    each("comments", |server| {
        let sql = "/*!99999 nonsense */; /*!40101 set @a = 'b;c' */; select @a";
        let events = events(&server.session.execute(sql, PAGE));
        assert!(finished(&events), "{events:?}");
        assert_eq!(cell(&server.session, "select @a"), "b;c");
    });
}

#[test]
fn loading_a_local_file_does_not_hang() {
    each("local_file", |server| {
        run(&server.session, "create table t (a int)");
        let sql = "load data local infile '/etc/hostname' into table t";
        assert!(fetch(&server.session, sql).is_err());
        assert_eq!(cell(&server.session, "select count(*) from t"), "0");
    });
}

#[test]
fn a_session_closed_by_the_server_says_so() {
    each("closed", |server| {
        let connection = server.open(|_| {});
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        let id = cell(&session, "select connection_id()");
        run(&server.session, &format!("kill {id}"));
        crate::common::block_on(session.closed());
        let error = fetch(&session, "select 1").unwrap_err();
        assert!(error.message.contains("closed"), "{error}");
        assert!(session.is_closed());

        // A server that loses patience with a paused result closes it as well.
        run(
            &server.session,
            &format!("create table t as {}", series(1_000_000)),
        );
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        run(&session, "set session net_write_timeout = 1");
        let query = session.execute("select a, repeat('x', 1000) from t", PAGE);
        until_paused(&query);
        std::thread::sleep(Duration::from_secs(4));
        query.fetch_more();
        query.finish();
        failure(&events(&query));
        assert!(session.is_closed());

        // Which is why we ask for more of it.
        let patience = "select @@session.net_write_timeout >= 86400";
        assert_eq!(cell(&server.session, patience), "1");
    });
}

#[test]
fn a_dropped_session_leaves_the_server() {
    each("dropped", |server| {
        let connection = server.open(|_| {});
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        let id = cell(&session, "select connection_id()");
        drop(session);
        let sql = format!("select count(*) from information_schema.processlist where id = {id}");
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            cell(&server.session, &sql) == "0"
        });
        assert!(gone);
    });
}
