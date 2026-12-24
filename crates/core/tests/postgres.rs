//! Running queries on a real server.

mod common;

use std::time::{Duration, Instant};

use common::{connect, events, open, run};
use otterbase_core::{Core, Origin, QueryEvent, TransactionState, TypeCategory};

fn rows(events: &[QueryEvent]) -> usize {
    let count = |e: &QueryEvent| match e {
        QueryEvent::Rows(batch) => batch.rows(),
        _ => 0,
    };
    events.iter().map(count).sum()
}

#[test]
fn reads_values_and_nulls() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let query = session.execute(
        "select 1 as id, null as nothing, '' as empty, '🦦' as otter",
        10,
    );
    let events = events(&query);
    assert!(
        matches!(&events[0], QueryEvent::Columns(c) if c.iter().map(|c| c.name.as_str())
            .eq(["id", "nothing", "empty", "otter"]))
    );
    let QueryEvent::Rows(batch) = &events[1] else {
        panic!("{events:?}")
    };
    let cells: Vec<_> = (0..4).map(|c| batch.cell(0, c)).collect();
    assert_eq!(cells, [Some("1"), None, Some(""), Some("🦦")]);
    assert!(matches!(events.last(), Some(QueryEvent::Finished { .. })));
}

#[test]
fn runs_several_statements_and_stops_at_an_error() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let query = session.execute("select 1; select 2, 3; select 1/0; select 4", 10);
    let events = events(&query);
    let sets = events
        .iter()
        .filter(|e| matches!(e, QueryEvent::Columns(_)))
        .count();
    assert!(sets >= 2, "{events:?}");
    assert!(
        matches!(events.last(), Some(QueryEvent::Failed(e)) if e.message.contains("division by zero"))
    );
    // The connection is still usable.
    let query = session.execute("select 1", 10);
    assert_eq!(rows(&self::events(&query)), 1);
}

#[test]
fn holds_the_server_back_until_more_rows_are_wanted() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let query = session.execute("select generate_series(1, 100000)", 1000);
    let rx = query.events();
    let page = || {
        let mut rows = 0;
        loop {
            match rx.recv_blocking().unwrap() {
                QueryEvent::Rows(batch) => rows += batch.rows(),
                QueryEvent::Paused => return rows,
                QueryEvent::Columns(_) => {}
                other => panic!("{other:?}"),
            }
        }
    };
    assert_eq!(page(), 1000);
    std::thread::sleep(Duration::from_millis(100));
    assert!(rx.is_empty(), "rows arrived without being asked for");
    query.fetch_more();
    assert_eq!(page(), 1000);
    // Cancelling while paused frees the connection for the next query.
    query.cancel();
    let next = session.execute("select 1", 10);
    assert_eq!(rows(&events(&next)), 1);
}

#[test]
fn quitting_stops_what_still_runs() {
    let Some((core, session)) = connect() else {
        return;
    };
    let (_other, watcher) = connect().unwrap();
    let running = || {
        let sql = "select 1 from pg_stat_activity where state = 'active' \
                   and query = 'select pg_sleep(61)'";
        common::fetch(&watcher, sql).unwrap().len() == 1
    };
    let _query = session.execute("select pg_sleep(61)", 100);
    while !running() {
        std::thread::sleep(Duration::from_millis(20));
    }
    core.shut_down();
    assert!(!running());
}

#[test]
fn a_result_of_exactly_one_page_finishes_without_a_pause() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let query = session.execute("select generate_series(1, 1000)", 1000);
    let events = events(&query);
    assert_eq!(rows(&events), 1000);
    assert!(!events.iter().any(|e| matches!(e, QueryEvent::Paused)));
}

#[test]
fn cancels_quickly() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let query = session.execute("select pg_sleep(30)", 10);
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    query.cancel();
    let events = events(&query);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(events.last(), Some(QueryEvent::Failed(e)) if e.message.contains("57014")));
}

#[test]
fn a_cancel_before_the_server_has_begun_still_counts() {
    let Some((_core, session)) = connect() else {
        return;
    };
    for round in 0..400 {
        let query = session.execute("select pg_sleep(20)", 10);
        std::thread::sleep(Duration::from_micros(round % 100 * 5));
        let started = Instant::now();
        query.cancel();
        let events = events(&query);
        assert!(started.elapsed() < Duration::from_secs(10), "round {round}");
        assert!(matches!(events.last(), Some(QueryEvent::Failed(_))));
    }
}

#[test]
fn a_late_cancel_never_hits_the_next_query() {
    let Some((_core, session)) = connect() else {
        return;
    };
    for round in 0..200 {
        let first = session.execute("select 1", 10);
        std::thread::sleep(Duration::from_micros(round * 5));
        drop(first);
        let second = session.execute("select pg_sleep(0.002)", 10);
        let events = events(&second);
        assert!(
            matches!(events.last(), Some(QueryEvent::Finished { .. })),
            "round {round}: {events:?}"
        );
    }
}

#[test]
fn errors_never_contain_the_password() {
    let core = Core::new().unwrap();
    for url in [
        "postgres://me:hunter2@127.0.0.1:1/db",
        "postgres://me:hunter2@127.0.0.1:port/db",
        "hunter2",
    ] {
        let Err(error) = core.connect(url).recv_blocking().unwrap() else {
            panic!()
        };
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }
}

#[test]
fn time_spent_paused_is_not_counted() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let query = session.execute("select generate_series(1, 1500)", 1000);
    let rx = query.events();
    while !matches!(rx.recv_blocking().unwrap(), QueryEvent::Paused) {}
    std::thread::sleep(Duration::from_millis(500));
    query.fetch_more();
    let events = events(&query);
    let Some(QueryEvent::Finished { elapsed }) = events.last() else {
        panic!("{events:?}")
    };
    assert!(*elapsed < Duration::from_millis(400), "{elapsed:?}");
}

#[test]
fn a_script_is_not_one_transaction() {
    let Some((_core, session)) = connect() else {
        return;
    };
    // As in psql, each statement stands on its own, so this works although
    // `vacuum` refuses to run in a transaction.
    run(
        &session,
        "create temp table kept (a int); insert into kept values (1); vacuum kept",
    );
    let query = session.execute("insert into kept values (2); select 1/0", 10);
    assert!(matches!(events(&query).last(), Some(QueryEvent::Failed(_))));
    assert_eq!(common::fetch(&session, "table kept").unwrap().len(), 2);
}

#[test]
fn columns_know_their_types_and_where_they_come_from() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    run(
        &session,
        "drop schema if exists column_info cascade; create schema column_info;
         create type column_info.mood as enum ('good');
         create table column_info.t (gone int, a numeric(10,2), m column_info.mood);
         alter table column_info.t drop column gone",
    );
    let query = session.execute(
        "select a, m, a + 1 as sum, array['x'] as list, m as m2 from column_info.t",
        10,
    );
    let Some(QueryEvent::Columns(columns)) = events(&query).into_iter().next() else {
        panic!()
    };
    let resolved = connection.resolve_columns(columns);
    let columns = resolved.recv_blocking().unwrap().unwrap();
    let types: Vec<_> = columns
        .iter()
        .map(|c| (c.type_name.as_str(), c.category))
        .collect();
    assert_eq!(
        types,
        [
            ("numeric(10,2)", TypeCategory::Number),
            ("column_info.mood", TypeCategory::Enum),
            ("numeric", TypeCategory::Number),
            ("text[]", TypeCategory::Array),
            ("column_info.mood", TypeCategory::Enum),
        ]
    );
    let source = columns[4].source.as_ref().unwrap();
    assert_eq!(source.table.as_ref().unwrap().to_string(), "column_info.t");
    assert_eq!(source.column.as_deref(), Some("m"));
    assert!(columns[2].source.is_none());
    run(&session, "drop schema column_info cascade");
}

#[test]
fn columns_stay_right_after_a_cancelled_query() {
    let Some((_core, session)) = connect() else {
        return;
    };
    for round in 0..50 {
        let first = session.execute("select 1 as a; select 'x' as b, 2 as c", 10);
        std::thread::sleep(Duration::from_micros(round * 20));
        drop(first);
        let second = events(&session.execute("select now() as d", 10));
        let QueryEvent::Columns(columns) = &second[0] else {
            panic!("{second:?}")
        };
        assert_eq!(columns[0].type_name, "timestamptz");
    }
}

#[test]
fn values_read_as_the_server_prints_them() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let sql = "select 1.10::numeric, 'NaN'::float8, '{1,NULL}'::int[], '\\x00ff'::bytea, \
               true, '1 day 2 hours'::interval, 'infinity'::date";
    let rows = common::fetch(&session, sql).unwrap();
    let row = rows.iter().next().unwrap();
    let cells: Vec<_> = (0..7).map(|ix| row.text(ix)).collect();
    assert_eq!(
        cells,
        [
            "1.10",
            "NaN",
            "{1,NULL}",
            "\\x00ff",
            "t",
            "1 day 02:00:00",
            "infinity"
        ]
    );
}

#[test]
fn reports_each_statement_notices_and_error_places() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let sql = "do $$ begin raise notice 'hi'; end $$; -- é\nselect 1;\nselect 'é', wrong";
    let events = events(&session.execute(sql, 10));
    assert!(
        matches!(&events[0], QueryEvent::Notice(n) if n.message == "hi" && n.severity == "NOTICE")
    );
    let done: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            QueryEvent::StatementDone(done) => Some((done.tag.as_deref(), done.rows)),
            _ => None,
        })
        .collect();
    assert_eq!(done, [(Some("DO"), 0), (Some("SELECT 1"), 1)]);
    let Some(QueryEvent::Failed(error)) = events.last() else {
        panic!("{events:?}")
    };
    assert_eq!(error.code.as_deref(), Some("42703"));
    assert_eq!(error.offset, sql.find("wrong"));
}

#[test]
fn knows_the_transaction_state() {
    let Some((_core, session)) = connect() else {
        return;
    };
    assert_eq!(session.transaction(), TransactionState::None);
    run(&session, "begin; select 1");
    assert_eq!(session.transaction(), TransactionState::Open);
    let _ = common::fetch(&session, "select 1/0");
    assert_eq!(session.transaction(), TransactionState::Failed);
    run(&session, "rollback");
    assert_eq!(session.transaction(), TransactionState::None);
}

#[test]
fn copying_through_the_client_does_not_hang() {
    let Some((_core, session)) = connect() else {
        return;
    };
    run(&session, "create temp table copied (a int)");
    for sql in ["copy copied from stdin", "copy copied to stdout"] {
        assert!(common::fetch(&session, sql).is_err());
        run(&session, "select 1");
    }
}

#[test]
fn a_closed_session_says_so() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let error = common::fetch(&session, "select pg_terminate_backend(pg_backend_pid())");
    assert!(error.is_err());
    common::block_on(session.closed());
    assert!(session.is_closed());
    assert!(common::fetch(&session, "select 1").is_err());
}

#[test]
fn every_statement_is_logged_without_passwords() {
    let Some((core, connection)) = open(|_| {}) else {
        return;
    };
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    let log = core.log().subscribe();
    events(&session.execute(
        "select generate_series(1, 3); alter role nobody_here password 'hunter2'",
        10,
    ));
    let (first, second) = (log.try_recv().unwrap(), log.try_recv().unwrap());
    assert_eq!(first.origin, Origin::User);
    assert_eq!(first.profile, Some(connection.profile().id));
    assert_eq!(first.sql, "select generate_series(1, 3)");
    assert_eq!((first.rows, first.error.as_ref()), (Some(3), None));
    assert_eq!(second.sql, "alter role nobody_here password '***'");
    assert!(second.error.as_ref().unwrap().contains("nobody_here"));
    run(connection.metadata(), "select 1");
    assert_eq!(log.try_recv().unwrap().origin, Origin::App);
    assert_eq!(core.log().recent().len(), 3);
}

#[test]
fn read_only_connections_never_write() {
    let Some((_core, writer)) = connect() else {
        return;
    };
    run(&writer, "create sequence if not exists read_only_test");
    let Some((core, connection)) = open(|profile| {
        profile.params.read_only = true;
        // The user's own options must not win.
        let options = "-c default_transaction_read_only=off".to_owned();
        profile.params.options.insert("options".into(), options);
    }) else {
        return;
    };
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    let state = "show default_transaction_read_only";
    let rows = common::fetch(&session, state).unwrap();
    assert_eq!(rows.iter().next().unwrap().text(0), "on");

    // Nothing of a script runs if a part of it isn't allowed.
    let refused = events(&session.execute("select 1; create table no (a int)", 10));
    assert_eq!(refused.len(), 1);
    assert!(
        matches!(&refused[0], QueryEvent::Failed(e) if e.message.contains("read-only") && e.offset == Some(10))
    );
    assert!(core.log().recent().last().unwrap().error.is_some());

    // What only the server can see, the server refuses.
    let error = common::fetch(&session, "select nextval('read_only_test')").unwrap_err();
    assert_eq!(error.code.as_deref(), Some("25006"));
    // `reset all` goes back to read-only, not to the server's default.
    run(&session, "reset all; discard all");
    let rows = common::fetch(&session, state).unwrap();
    assert_eq!(rows.iter().next().unwrap().text(0), "on");
}

#[test]
fn a_session_made_writable_behind_our_back_is_refused() {
    let Some((_core, writer)) = connect() else {
        return;
    };
    run(
        &writer,
        "create or replace function make_writable() returns text language sql
         as $$ select set_config('default_transaction_read_only', 'off', false) $$",
    );
    let Some((_core, connection)) = open(|profile| profile.params.read_only = true) else {
        return;
    };
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    run(&session, "select make_writable()");
    let error = common::fetch(&session, "select 1").unwrap_err();
    assert!(error.message.contains("read-only"), "{error}");
    run(&writer, "drop function make_writable");
}

#[test]
fn a_read_only_connection_reads_definitions() {
    let Some((_core, connection)) = open(|profile| profile.params.read_only = true) else {
        return;
    };
    let schema = otterbase_core::catalog::Introspect::schema("pg_catalog");
    let catalog = connection.introspect(schema).recv_blocking().unwrap();
    assert!(!catalog.unwrap().schemas.is_empty());
    let table = otterbase_core::catalog::ObjectName::new("pg_catalog", "pg_class");
    let details = connection.describe_table(&table).recv_blocking().unwrap();
    assert!(details.unwrap().is_some());
    // Completion needs to know where names are looked for.
    let path = connection.dialect().default_search_path_query().unwrap();
    let rows = common::fetch(connection.metadata(), path).unwrap();
    assert!(rows.iter().any(|row| row.text(0) == "public"));
    // Only exactly that gets through.
    let other = path.replace("search_path", "default_transaction_read_only");
    assert!(common::fetch(connection.metadata(), &other).is_err());
}

#[test]
fn browsing_does_not_wait_for_a_running_query() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    let _busy = session.execute("select pg_sleep(20)", 10);
    let started = Instant::now();
    run(connection.metadata(), "select 1");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_silent_server_does_not_hold_us_forever() {
    // The system accepts, but nobody ever reads.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let core = Core::new().unwrap();
    let url = format!("postgres://a@127.0.0.1:{port}/b?connect_timeout=1");
    let started = Instant::now();
    let error = core.connect(&url).recv_blocking().unwrap().err().unwrap();
    assert_eq!(error.kind, otterbase_core::ConnectErrorKind::Unreachable);
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert!(started.elapsed() < Duration::from_secs(3));
}
