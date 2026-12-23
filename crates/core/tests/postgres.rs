//! Runs against a real server. See the README for how to start one.
//! Tests are skipped, loudly, when OTTERBASE_TEST_URL is not set.

use std::time::{Duration, Instant};

use otterbase_core::{Core, Query, QueryEvent, Session};

fn url() -> Option<String> {
    let url = std::env::var("OTTERBASE_TEST_URL").ok();
    if url.is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_URL is not set");
    }
    url
}

fn connect() -> Option<(Core, Session)> {
    let core = Core::new().unwrap();
    let session = core.connect(&url()?).recv_blocking().unwrap().unwrap();
    Some((core, session))
}

fn events(query: &Query) -> Vec<QueryEvent> {
    let rx = query.events();
    std::iter::from_fn(|| rx.recv_blocking().ok()).collect()
}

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
        matches!(&events[0], QueryEvent::Columns(c) if c == &["id", "nothing", "empty", "otter"])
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
    assert!(matches!(events.last(), Some(QueryEvent::Failed(m)) if m.contains("division by zero")));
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
    assert!(matches!(events.last(), Some(QueryEvent::Failed(m)) if m.contains("57014")));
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
