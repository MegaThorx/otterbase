//! Runs of several statements, and what happens to rows nobody waits for.
mod common;

use std::time::{Duration, Instant};

use common::{connect, events, fetch, run};
use otterbase_core::{
    Origin, Query, QueryEvent, Request, Session, StatementSummary, TransactionState,
    dialect::Isolation,
};

const PAGE: usize = 1000;

fn done(events: &[QueryEvent]) -> Vec<&StatementSummary> {
    let done = events.iter().filter_map(|event| match event {
        QueryEvent::StatementDone(done) => Some(done),
        _ => None,
    });
    done.collect()
}

fn until_paused(query: &Query) {
    let rx = query.events();
    while !matches!(rx.recv_blocking().unwrap(), QueryEvent::Paused) {}
}

fn count(session: &Session, table: &str) -> String {
    let rows = fetch(session, &format!("select count(*) from {table}")).unwrap();
    rows.iter().next().unwrap().text(0).to_owned()
}

#[test]
fn a_long_result_does_not_hold_up_the_statements_after_it() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let query = session.execute(
        "select generate_series(1, 30000); select generate_series(1, 30000)",
        PAGE,
    );
    until_paused(&query);
    query.finish();
    let sql = "select generate_series(1, 30000); select generate_series(1, 30000); select 1";
    let events = events(&session.execute(sql, PAGE));
    assert!(
        matches!(events.last(), Some(QueryEvent::Finished { .. })),
        "{events:?}"
    );
    let cut: Vec<_> = done(&events).iter().map(|done| done.cut_off).collect();
    assert_eq!(cut, [Some(1000), Some(1000), None]);
}

#[test]
fn finishing_a_paused_change_keeps_it() {
    let Some((_core, session)) = connect() else {
        return;
    };
    run(
        &session,
        "create temp table t as select generate_series(1, 5000) a, 0 b",
    );
    let query = session.execute("update t set b = 1 returning repeat('x', 5000)", PAGE);
    until_paused(&query);
    query.finish();
    let events = events(&query);
    let summary = done(&events)[0];
    assert_eq!((summary.rows, summary.cut_off), (5000, Some(1000)));
    assert_eq!(count(&session, "t where b = 1"), "5000");

    // The same when nobody listens any more.
    let query = session.execute("update t set b = 2 returning repeat('x', 5000)", PAGE);
    until_paused(&query);
    query.finish();
    drop(query);
    assert_eq!(count(&session, "t where b = 2"), "5000");
}

#[test]
fn finishing_keeps_an_open_transaction_usable() {
    let Some((_core, session)) = connect() else {
        return;
    };
    run(&session, "begin; create temp table t (a int)");
    let query = session.execute("select generate_series(1, 5000)", PAGE);
    until_paused(&query);
    query.finish();
    assert_eq!(count(&session, "t"), "0");
    assert_eq!(session.transaction(), TransactionState::Open);
    run(&session, "rollback");
}

#[test]
fn finishing_a_huge_query_does_not_read_it_all() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let query = session.execute(
        "select a, repeat('x', 1000) from generate_series(1, 100000000) a",
        PAGE,
    );
    until_paused(&query);
    let started = Instant::now();
    query.finish();
    run(&session, "select 1");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn begins_a_transaction_only_where_one_is_missing() {
    let Some((core, session)) = connect() else {
        return;
    };
    let log = core.log().subscribe();
    let begin = |sql: &str| {
        events(&session.run(Request {
            sql: sql.to_owned(),
            origin: Origin::User,
            page: PAGE,
            begin: Some(session.driver().dialect().begin(Isolation::Serializable)),
        }))
    };
    let events = begin("create temp table t (a int); insert into t values (1)");
    assert_eq!(done(&events).len(), 2);
    assert_eq!(session.transaction(), TransactionState::Open);
    let level = fetch(&session, "show transaction_isolation").unwrap();
    assert_eq!(level.iter().next().unwrap().text(0), "serializable");
    begin("commit; insert into t values (2)");
    assert_eq!(session.transaction(), TransactionState::Open);
    begin("select 1/0");
    assert_eq!(session.transaction(), TransactionState::Failed);
    begin("rollback");
    assert_eq!(session.transaction(), TransactionState::None);
    assert_eq!(count(&session, "t"), "1");
    let begins = std::iter::from_fn(|| log.try_recv().ok()).filter(|e| e.sql.starts_with("begin"));
    assert_eq!(
        begins.map(|e| e.origin).collect::<Vec<_>>(),
        [Origin::App, Origin::App]
    );
}

#[test]
fn tells_where_names_are_looked_for() {
    let Some((_core, session)) = connect() else {
        return;
    };
    run(
        &session,
        "set search_path to information_schema, missing, public",
    );
    let sql = session.driver().dialect().search_path_query().unwrap();
    let rows = fetch(&session, sql).unwrap();
    let names: Vec<_> = rows.iter().map(|row| row.text(0).to_owned()).collect();
    assert_eq!(names, ["pg_catalog", "information_schema", "public"]);

    // A new session doesn't have this path, and asking doesn't change it.
    let dialect = session.driver().dialect();
    let default = dialect.default_search_path_query().unwrap();
    let rows = fetch(&session, default).unwrap();
    let names: Vec<_> = rows.iter().map(|row| row.text(0).to_owned()).collect();
    assert_eq!(names, ["pg_catalog", "public"]);
    assert_eq!(fetch(&session, sql).unwrap().len(), 3);
}

#[test]
fn examining_a_statement_does_not_run_it() {
    let Some((_core, session)) = connect() else {
        return;
    };
    let examine = |sql: &str| {
        let answer = session.examine(sql).recv_blocking().unwrap();
        answer.expect("Postgres can do this")
    };
    run(&session, "create temp table t (a int)");
    assert_eq!(examine("insert into t values (1)"), Ok(()));
    assert_eq!(examine("select a, $1::int from t"), Ok(()));
    assert_eq!(count(&session, "t"), "0");
    let error = examine("select 'é', a frm t").unwrap_err();
    assert_eq!(error.code.as_deref(), Some("42601"));
    assert_eq!(error.offset, Some("select 'é', a frm ".len()));
    // Two at once could get a second one past the checks.
    assert!(examine("select 1; insert into t values (1)").is_err());
    // The session still tells results apart.
    let rows = fetch(&session, "select a as otter from t union select 5").unwrap();
    assert_eq!(rows.iter().next().unwrap().text(0), "5");
    assert_eq!(count(&session, "t"), "0");
}

#[test]
fn a_query_whose_function_writes_is_never_stopped_halfway() {
    let Some((_core, session)) = connect() else {
        return;
    };
    run(
        &session,
        "create temp table t (a int); \
         create function pg_temp.keep(i int) returns text language sql volatile \
         as 'insert into t values (i) returning repeat(''x'', 5000)'",
    );
    let select = "select pg_temp.keep(i) from generate_series(1, 5000) i";
    let events = events(&session.execute(&format!("{select}; select 1"), PAGE));
    assert!(matches!(events.last(), Some(QueryEvent::Finished { .. })));
    assert_eq!(count(&session, "t"), "5000");

    let query = session.execute(select, PAGE);
    until_paused(&query);
    query.finish();
    drop(query);
    assert_eq!(count(&session, "t"), "10000");
}
