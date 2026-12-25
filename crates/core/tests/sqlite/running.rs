use std::time::{Duration, Instant};

use async_channel::Receiver;
use otterbase_core::{QueryEvent, TransactionState};

use crate::{
    File, all,
    common::{events, fetch},
    count, one, setup,
};

const MANY: &str = "create table t (id integer primary key, a text); \
    with recursive n(i) as (select 1 union all select i + 1 from n where i < 300000) \
    insert into t select i, 'a value that is a little longer ' || i from n";

/// Rows until the next pause, and whether there was one.
fn page(rx: &Receiver<QueryEvent>) -> (Vec<String>, Option<QueryEvent>) {
    let mut rows = Vec::new();
    loop {
        match rx.recv_blocking().unwrap() {
            QueryEvent::Rows(batch) => {
                rows.extend((0..batch.rows()).map(|row| batch.cell(row, 0).unwrap().to_owned()));
            }
            QueryEvent::Paused => return (rows, None),
            end @ (QueryEvent::Failed(_) | QueryEvent::Finished { .. }) => {
                return (rows, Some(end));
            }
            _ => {}
        }
    }
}

#[test]
fn every_value_says_what_it_is() {
    let file = File::new("");
    let session = file.session();
    let rows = fetch(
        &session,
        "select 1, 1.0, '1', x'31', null, 0.1 + 0.2, 9e999, cast(x'ff' as text), '🦦', 1e300",
    )
    .unwrap();
    let row = rows.iter().next().unwrap();
    use otterbase_core::Storage::*;
    let expected = [
        Some(("1", Integer)),
        Some(("1.0", Real)),
        Some(("1", Text)),
        Some(("0x31", Blob)),
        None,
        Some(("0.30000000000000004", Real)),
        Some(("Inf", Real)),
        Some(("0xFF", BrokenText)),
        Some(("🦦", Text)),
        Some(("1.0e+300", Real)),
    ];
    for (ix, expected) in expected.into_iter().enumerate() {
        let stored = row.stored(ix);
        let found = stored
            .as_ref()
            .map(|value| (value.text.as_str(), value.storage.unwrap()));
        assert_eq!(found, expected);
    }
}

#[test]
fn runs_scripts_and_points_at_mistakes() {
    let file = File::new("");
    let session = file.session();
    let script = "create table t (a unique); insert into t values (1), (2);\n\
        create trigger g after insert on t begin delete from t where a = 1; select 2; end;\n\
        insert into t values (3) returning a; update t set a = a + 10; select * from t; select nix";
    let events = events(&session.execute(script, 100));
    let done: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            QueryEvent::StatementDone(done) => Some(done.rows),
            _ => None,
        })
        .collect();
    assert_eq!(done, [0, 2, 0, 1, 2, 2]);
    let Some(QueryEvent::Failed(error)) = events.last() else {
        panic!("{events:?}");
    };
    assert_eq!(error.message, "no such column: nix");
    assert_eq!(error.offset, script.find("nix"));
    let error = fetch(&session, "insert into t values (12)").unwrap_err();
    assert_eq!(error.code.as_deref(), Some("SQLITE_CONSTRAINT_UNIQUE"));
    let error = fetch(&session, "select ?1").unwrap_err();
    assert_eq!(error.message, "The parameter ?1 has no value.");
    assert!(fetch(&session, "select 1\0, 2").is_err());
}

#[test]
fn a_result_that_waits_lets_others_write() {
    let file = File::new(MANY);
    let session = file.session();
    let query = session.execute("select id from t", 1000);
    let rx = query.events();
    assert_eq!(page(&rx).0.len(), 1000);
    let other = file.other();
    let started = Instant::now();
    while other
        .execute_batch("create table if not exists x (a)")
        .is_err()
    {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the file stays locked"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // What is already read ahead still comes, and nothing that doesn't fit.
    let mut last = 1000;
    loop {
        query.fetch_more();
        let (rows, end) = page(&rx);
        for row in rows {
            last += 1;
            assert_eq!(row, last.to_string());
        }
        match end {
            None => {}
            Some(QueryEvent::Finished { .. }) => break assert_eq!(last, 300_000),
            Some(QueryEvent::Failed(error)) => {
                assert!(
                    error.message.contains("changed while this result waited"),
                    "{error}"
                );
                break;
            }
            Some(other) => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_long_result_comes_in_pieces_and_completely() {
    let file = File::new(&format!("{MANY}; update t set a = a || hex(zeroblob(50))"));
    let session = file.session();
    let query = session.execute("select id, a from t order by id desc", 50_000);
    let rx = query.events();
    let mut next = 300_000;
    loop {
        let (rows, end) = page(&rx);
        for row in rows {
            assert_eq!(row, next.to_string());
            next -= 1;
        }
        if let Some(end) = end {
            assert!(matches!(end, QueryEvent::Finished { .. }), "{end:?}");
            break;
        }
        // Long enough for the file to be let go each time.
        std::thread::sleep(Duration::from_millis(500));
        query.fetch_more();
    }
    assert_eq!(next, 0);
}

#[test]
fn changes_are_kept_even_if_nobody_reads_what_they_return() {
    let file = File::new(MANY);
    let session = file.session();
    let query = session.execute("update t set a = 'x' returning id", 10);
    assert_eq!(page(&query.events()).0.len(), 10);
    let other = file.other();
    let changed: i64 = other
        .query_row("select count(*) from t where a = 'x'", [], |row| row.get(0))
        .unwrap();
    assert_eq!(changed, 300_000);
    query.finish();
    assert_eq!(one(&session, "select count(*) from t where a <> 'x'"), "0");
}

#[test]
fn cancelling_is_quick_and_leaves_the_session_usable() {
    let file = File::new("create table t (a); insert into t values (1)");
    let session = file.session();
    let endless = "with recursive n(i) as (select 1 union all select i + 1 from n) \
                   select count(*) from n";
    for begin in ["", "begin; insert into t values (2)"] {
        if !begin.is_empty() {
            setup(&session, begin);
        }
        let query = session.execute(endless, 10);
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        query.cancel();
        let events = events(&query);
        assert!(matches!(events.last(), Some(QueryEvent::Failed(e)) if e.message == "Cancelled."));
        assert!(started.elapsed() < Duration::from_millis(500));
    }
    // A query that is stopped leaves the transaction alone, but a statement
    // that writes takes all of it back.
    assert_eq!(session.transaction(), TransactionState::Open);
    assert_eq!(one(&session, "select count(*) from t"), "2");
    let query = session.execute(
        "insert into t with recursive n(i) as (select 1 union all select i + 1 from n) \
         select i from n",
        10,
    );
    std::thread::sleep(Duration::from_millis(200));
    query.cancel();
    events(&query);
    assert_eq!(session.transaction(), TransactionState::None);
    assert_eq!(one(&session, "select count(*) from t"), "1");
}

#[test]
fn waiting_for_a_lock_ends_when_asked_to() {
    let file = File::with("create table t (a)", |profile| {
        profile
            .params
            .options
            .insert("busy_timeout".into(), "60".into());
    });
    let session = file.session();
    let other = file.other();
    other.execute_batch("begin immediate").unwrap();
    let query = session.execute("insert into t values (1)", 10);
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    query.cancel();
    events(&query);
    assert!(started.elapsed() < Duration::from_millis(500));
    // Without a cancel it goes on as soon as it can.
    let query = session.execute("insert into t values (2)", 10);
    std::thread::sleep(Duration::from_millis(100));
    // Each time the session tries, it is in the way for a moment.
    other.busy_timeout(Duration::from_secs(10)).unwrap();
    other.execute_batch("commit").unwrap();
    assert!(matches!(
        events(&query).last(),
        Some(QueryEvent::Finished { .. })
    ));
    assert_eq!(all(&session, "select a from t"), [["2"]]);
}

#[test]
fn slow_rows_arrive_one_by_one() {
    let file = File::new("create table t (id integer primary key)");
    let session = file.session();
    // The second row takes for ever.
    let query = session.execute(
        "select 1 union all select count(*) from \
         (with recursive n(i) as (select 1 union all select i + 1 from n) select i from n)",
        100,
    );
    let rx = query.events();
    let started = Instant::now();
    loop {
        if let QueryEvent::Rows(batch) = rx.recv_blocking().unwrap() {
            assert_eq!(batch.cell(0, 0), Some("1"));
            break;
        }
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    query.cancel();
    assert!(count(&events(&query)) == 0);
}

#[test]
fn examining_runs_nothing() {
    let file = File::new("create table t (a)");
    let session = file.session();
    let examine = |sql: &str| session.examine(sql).recv_blocking().unwrap();
    assert_eq!(examine("insert into t values (1)"), Some(Ok(())));
    assert_eq!(examine("pragma foreign_keys = off"), Some(Ok(())));
    assert_eq!(examine("explain pragma foreign_keys = off"), Some(Ok(())));
    let error = examine("select a, b from t").unwrap().unwrap_err();
    assert_eq!(error.offset, Some(10));
    assert_eq!(one(&session, "pragma foreign_keys"), "1");
    assert_eq!(one(&session, "select count(*) from t"), "0");
}
