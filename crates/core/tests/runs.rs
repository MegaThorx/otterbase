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

/// How long a query with far more rows than anyone can wait for goes on after
/// its first page.
fn time_to_stop(session: &Session, sql: &str) -> Duration {
    let query = session.execute(sql, PAGE);
    until_paused(&query);
    let started = Instant::now();
    query.finish();
    let events = events(&query);
    assert_eq!(done(&events)[0].rows, 1000, "{sql}");
    started.elapsed()
}

/// Checks that a query over 5000 numbers goes to its end though only a page of
/// it is wanted. Something it reads writes for each row.
#[track_caller]
fn assert_reads_to_the_end(session: &Session, sql: &str) {
    let before = count(session, "effects.written");
    let query = session.execute(sql, PAGE);
    until_paused(&query);
    query.finish();
    let events = events(&query);
    let summary = done(&events)[0];
    assert_eq!(summary.rows, 5000, "{sql}");
    let written: u64 = count(session, "effects.written").parse().unwrap();
    let written = written - before.parse::<u64>().unwrap();
    assert!(written >= 5000, "{sql}: {written}");
}

#[test]
fn nothing_a_query_calls_unseen_is_stopped_halfway() {
    let Some((_core, session)) = connect() else {
        return;
    };
    run(
        &session,
        "drop schema if exists effects cascade; create schema effects; \
         set search_path = effects, public; \
         create table written (a int); \
         create sequence numbers; \
         create table source as select a, repeat('x', 5000) pad from generate_series(1, 5000) a; \
         create function writes(i int) returns int language sql volatile \
           as 'insert into effects.written values (i) returning a'; \
         create function promises(i int) returns int language plpgsql immutable \
           as 'begin return effects.writes(i); end'; \
         create function twice(i int, j int) returns bool language sql \
           as 'select effects.writes(i) > 0'; \
         create operator <<<>>> (function = twice, leftarg = int, rightarg = int)",
    );
    run(
        &session,
        "create view plain as select a, pad from source where lower(pad) > '' and random() >= 0; \
         create view nested_plain as select * from plain; \
         create view direct as select writes(a), pad from source; \
         create view nested as select * from direct; \
         create view \"Odd \"\"name\" as select * from nested; \
         create view promised as select promises(a), pad from source; \
         create view signs as select a <<<>>> 1, pad from source; \
         create view counts as select nextval('numbers'), pad from source; \
         create view inner_query as select a, pad from source \
           where a in (select writes(b.a) from source b); \
         create table guarded as table source; \
         create policy p on guarded using (writes(a) > 0); \
         alter table guarded enable row level security; \
         alter table guarded force row level security; \
         create table harmless as table source; \
         create policy p on harmless using (a > 0); \
         alter table harmless enable row level security",
    );
    for sql in [
        "source",
        "effects.source",
        "plain",
        "nested_plain",
        "harmless",
    ] {
        let sql = format!("select a.* from {sql} a, source b, source c");
        let time = time_to_stop(&session, &sql);
        eprintln!("{sql}: stopped after {time:?}");
        assert!(time < Duration::from_secs(5), "{sql}: {time:?}");
    }
    for sql in [
        "select * from direct",
        "select * from nested",
        "with x as (select * from NESTED) select * from x",
        "select * from effects.\"Odd \"\"name\"",
        "select * from promised",
        "select * from signs",
        "select * from inner_query",
        "select a <<<>>> 1, pad from source",
    ] {
        assert_reads_to_the_end(&session, sql);
    }

    // A sequence isn't a table with rows, but counts just the same.
    let query = session.execute("select * from counts", PAGE);
    until_paused(&query);
    query.finish();
    drop(query);
    let last = fetch(&session, "select last_value from numbers").unwrap();
    assert_eq!(last.iter().next().unwrap().text(0), "5000");

    // Superusers don't see row policies.
    run(
        &session,
        "drop role if exists otterbase_effects; create role otterbase_effects; \
         grant all on schema effects to otterbase_effects; \
         grant all on all tables in schema effects to otterbase_effects; \
         set role otterbase_effects",
    );
    assert_reads_to_the_end(&session, "select * from guarded");
    run(
        &session,
        "reset role; drop owned by otterbase_effects; drop role otterbase_effects",
    );

    // The same between statements.
    let before: u64 = count(&session, "written").parse().unwrap();
    let events = events(&session.execute("select * from nested; select 1", PAGE));
    assert_eq!(done(&events).len(), 2);
    assert_eq!(count(&session, "written"), (before + 5000).to_string());

    // `row.name` calls a function, and so does a cast that nobody sees.
    run(
        &session,
        "create function mark(source) returns int language sql as 'select effects.writes($1.a)'",
    );
    assert_reads_to_the_end(&session, "select s.mark, pad from source s");
    run(
        &session,
        "create domain checked as int check (writes(value) > 0)",
    );
    assert_reads_to_the_end(&session, "select a::checked, pad from source");
    run(&session, "drop schema effects cascade");
}
