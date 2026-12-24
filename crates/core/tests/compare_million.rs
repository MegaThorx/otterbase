//! A million rows against a million others, with little memory. This is the
//! only test in its program, because the memory is that of the whole process.
#![cfg(target_os = "linux")]

mod common;

use std::{fs, time::Instant};

use common::{fetch, place::Place, run};
use otterbase_core::{
    catalog::ObjectName,
    compare::{
        Comparison, CopyTable, CopyTables, RowChoice, RowState, Sync, SyncOptions, TablePair,
        TableSync,
    },
};

/// Far less than the rows take up.
const MAX_MEMORY: u64 = 160;

/// The most memory this process has had so far, in megabytes.
fn peak() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmHWM:"));
    let size = line.unwrap().split_whitespace().nth(1).unwrap();
    size.parse::<u64>().unwrap() / 1024
}

fn timed<T>(what: &str, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let result = work();
    let seconds = started.elapsed().as_secs_f64();
    eprintln!("{what:<46} {seconds:>6.2} s, peak {} MB", peak());
    result
}

#[test]
fn a_million_rows_in_little_memory() {
    let places = Place::all();
    for place in &places {
        place.schema("compare_million");
        let (types, rows) = match place.is_postgres() {
            true => (
                "(id int primary key, k varchar(40) unique, n numeric(12,2), t timestamp, v text)",
                "select i, md5(i::text), i / 100.0, \
                 timestamp '2020-01-01' + i * interval '1 second', repeat(md5(i::text), 3) \
                 from generate_series(1, 1000000) i",
            ),
            false => (
                "(id int primary key, k varchar(40) character set utf8mb4 not null unique, \
                 n decimal(12,2), t datetime, v text character set utf8mb4)",
                "select i, md5(i), i / 100.0, date_add('2020-01-01', interval i second), \
                 repeat(md5(i), 3) from (select 1 + a.d + 10 * b.d + 100 * c.d + 1000 * e.d + \
                 10000 * f.d + 100000 * g.d i from D a, D b, D c, D e, D f, D g) i",
            ),
        };
        let digits = "(select 0 d union all select 1 union all select 2 union all select 3 union all \
                      select 4 union all select 5 union all select 6 union all select 7 union all \
                      select 8 union all select 9)";
        run(
            &place.session,
            &format!(
                "create table compare_million.a {types}; insert into compare_million.a {}",
                rows.replace("D ", &format!("{digits} "))
            ),
        );
        run(
            &place.session,
            &format!(
                "create table compare_million.b {types}; \
                 insert into compare_million.b select * from compare_million.a where id % 10 <> 3; \
                 update compare_million.b set v = 'changed' where id % 10 = 4; \
                 insert into compare_million.b select id + 1000000, concat(k, 'x'), n, t, v \
                 from compare_million.a where id % 10 = 5"
            ),
        );
    }
    let table = |name: &str| ObjectName::new("compare_million", name);
    for (now, wanted) in [(0, 0), (1, 1), (2, 2), (0, 1), (2, 0)] {
        let (Some(now), Some(wanted)) = (places.get(now), places.get(wanted)) else {
            continue;
        };
        let name = |place: &Place| place.connection.server().version.clone();
        let what = format!("{} from {}", name(now), name(wanted));
        for key in ["id", "k"] {
            let mut pair = TablePair::new(table("a"), table("b"));
            pair.key = vec![key.into()];
            let other = wanted.connection.clone();
            let diff = timed(&format!("{what}, compare by {key}"), || {
                now.work(move |now, control| Comparison::new(now, &other).compare(&pair, control))
                    .unwrap()
            });
            let counts = RowState::ALL.map(|state| diff.rows.count(Some(state)));
            assert_eq!(counts, [100_000; 3]);
            assert_eq!(diff.same, 800_000);
            if key == "k" {
                continue;
            }
            let choice = RowChoice {
                delete: true,
                ..RowChoice::default()
            };
            let sync = Sync {
                tables: vec![TableSync { diff, choice }],
                options: SyncOptions::default(),
            };
            let done = timed(&format!("{what}, change 300 000 rows"), || {
                now.work(move |now, control| sync.run(now, control))
                    .unwrap()
            });
            assert_eq!(
                (done.inserted, done.updated, done.deleted),
                (100_000, 100_000, 100_000)
            );
            let sum = |place: &Place, table: &str| {
                let sql = format!(
                    "select count(*), sum(id), sum(n), min(k), sum(length(v)), max(t) \
                     from compare_million.{table}"
                );
                let rows = fetch(&place.session, &sql).unwrap();
                let row = rows.iter().next().unwrap();
                (0..6).map(|ix| row.string(ix)).collect::<Vec<_>>()
            };
            assert_eq!(sum(now, "a"), sum(wanted, "b"));
            // Back to what it was.
            run(
                &now.session,
                "delete from compare_million.a where id > 1000000; \
                 update compare_million.a set v = repeat(k, 3) \
                 where id % 10 = 4",
            );
            restore(now);
        }
    }
    for (from, to) in [(0, 0), (0, 1), (1, 2), (2, 0)] {
        let (Some(from), Some(to)) = (places.get(from), places.get(to)) else {
            continue;
        };
        let name = |place: &Place| place.connection.server().version.clone();
        let what = format!("{} to {}, copy and compare", name(from), name(to));
        let job = CopyTables::new(vec![CopyTable::new(table("a"), table("copy"))]);
        let other = from.connection.clone();
        let done = timed(&what, || {
            to.work(move |to, control| job.plan(&other, to, control)?.run(&other, to, control))
                .unwrap()
        });
        assert_eq!((done.rows, done.bad), (1_000_000, 0));
        run(&to.session, "drop table compare_million.copy");
    }
    assert!(peak() < MAX_MEMORY, "{} MB", peak());
    places
        .iter()
        .for_each(|place| place.drop_schema("compare_million"));
}

/// Puts back the rows that were deleted.
fn restore(place: &Place) {
    let sql = match place.is_postgres() {
        true => {
            "insert into compare_million.a select i, md5(i::text), i / 100.0, \
                 timestamp '2020-01-01' + i * interval '1 second', repeat(md5(i::text), 3) \
                 from generate_series(3, 1000000, 10) i; analyze compare_million.a"
        }
        false => {
            "insert into compare_million.a select i, md5(i), i / 100.0, \
                  date_add('2020-01-01', interval i second), repeat(md5(i), 3) \
                  from (select id - 1 i from compare_million.a where id % 10 = 4) q"
        }
    };
    run(&place.session, sql);
}
