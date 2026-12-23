//! How much a huge MySQL table takes, in a process without other tests.

mod common;
#[path = "mysql/server.rs"]
#[expect(dead_code, reason = "the rest is for the other tests")]
mod server;

use std::time::{Duration, Instant};

use common::run;
use otterbase_core::QueryEvent;
use server::{cell, each, series, until_paused};

const PAGE: usize = 1000;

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
        // The rows are 200 MB.
        assert!(grown < 30_000, "{grown} kB");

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
