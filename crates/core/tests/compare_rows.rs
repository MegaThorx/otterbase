//! Comparing rows and making them the same, against real servers. What comes
//! out is checked by the servers themselves, not by the code that did it.

mod common;

use common::{fetch, place::Place, run};
use otterbase_core::{
    catalog::ObjectName,
    compare::{
        Comparison, RowChoice, RowState, Sync, SyncOptions, Synced, TableDiff, TablePair, TableSync,
    },
    transfer::JobError,
};

const EVERYTHING: RowChoice = RowChoice {
    insert: true,
    update: true,
    delete: true,
    except: std::collections::BTreeSet::new(),
};

fn compare(now: &Place, wanted: &Place, pair: TablePair) -> Result<TableDiff, JobError> {
    let wanted = wanted.connection.clone();
    now.work(move |now, control| Comparison::new(now, &wanted).compare(&pair, control))
}

fn sync(
    place: &Place,
    diffs: Vec<TableDiff>,
    choice: &RowChoice,
    options: SyncOptions,
) -> Result<Synced, JobError> {
    let tables = diffs.into_iter().map(|diff| TableSync {
        diff,
        choice: choice.clone(),
    });
    let sync = Sync {
        tables: tables.collect(),
        options,
    };
    place.work(move |connection, control| sync.run(connection, control))
}

fn counts(diff: &TableDiff) -> [u64; 3] {
    RowState::ALL.map(|state| diff.rows.count(Some(state)))
}

/// Whether the server itself finds the two tables the same, down to the last
/// byte.
fn assert_same(place: &Place, a: &str, b: &str) {
    if place.is_postgres() {
        for (a, b) in [(a, b), (b, a)] {
            let sql =
                format!("select t::text from {a} t except all select t::text from {b} t limit 3");
            let left: Vec<_> = fetch(&place.session, &sql)
                .unwrap()
                .iter()
                .map(|r| r.string(0))
                .collect();
            assert!(left.is_empty(), "only in {a}: {left:?}");
        }
    } else {
        let sum = |table: &str| {
            let rows = fetch(&place.session, &format!("checksum table {table} extended")).unwrap();
            rows.iter().next().unwrap().string(1)
        };
        assert_eq!(sum(a), sum(b), "{a} and {b}");
    }
}

const POSTGRES_TYPES: &str = r#"(
    "Id ""x"" t." bigint, "k y" varchar(40) collate "C", flag boolean, small smallint,
    exact numeric, money numeric(12,3), cash money, single real, double double precision,
    note text, fixed char(5), bytes bytea, day date, clock time(3), zoned timetz,
    moment timestamp(4), stamp timestamptz, span interval, doc json, docb jsonb, id uuid,
    bits bit(4), more varbit, list int[], words text[], spot point, net inet, range int4range,
    x xml, mood SCHEMA.mood, price SCHEMA.price, twice bigint generated always as (small * 2) stored,
    primary key ("Id ""x"" t.", "k y"))"#;

const POSTGRES_VALUES: &[&str] = &[
    r#"(1, 'a', true, 1, 1.50, 1.5, 12.34, 0.1, 0.1, 'é🦦\\ \t', 'ab', '\x00ff', '2020-02-29',
        '10:00:00.123', '10:00+02', '2020-01-01 10:00:00.1234', '2020-06-01 10:00:00.123456+02',
        '1 day 25 hours', '{"b": 1.0, "a" : [1e2]}', '{"b": 1.0}',
        'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '0101', '1', '{1,null}', '{"a,b","\"",""}',
        '(1.5,2)', '10.0.0.1/8', '[1,5)', '<a>x</a>', 'good', 5.50)"#,
    r#"(-9223372036854775808, 'A', false, -32768, 'NaN', -0.001, -1234567.89, 'NaN',
        'Infinity', '', '', '\x', '0044-03-15 BC', '24:00', '00:00-12', 'infinity',
        '-infinity', '-1 mon', 'null', 'null', null, '0000', '', '{}', '{}', null, '::1',
        'empty', '', 'bad ''one''', null)"#,
    r#"(9223372036854775807, E'\n\t\\N', null, 32767, 123456789012345678901234567890.123456789,
        null, null, 3.4028235e38, 5e-324, '\N', null, null, '10000-01-01', null, null,
        '9999-12-31 23:59:59.9999', '0001-01-01 00:00:00+00 BC', null, null, null, null, null,
        null, null, null, null, null, null, null, null, null)"#,
    r#"(1, 'ä', null, null, 1e-20, null, null, 1e-45, 1.7976931348623157e308, null, null, null,
        null, null, null, null, null, null, null, null, null, null, null, null, null, null, null,
        null, null, null, null)"#,
];

const MYSQL_TYPES: &str = r#"(
    `Id ``x`` t.` bigint unsigned, `k y` varchar(40) character set utf8mb4, flag tinyint(1),
    small smallint, exact decimal(65,30), single float, `double` double, note text,
    fixed char(5), latin varchar(20) character set latin1, bin binary(4), vary varbinary(9),
    bytes blob, day date, clock time(3), moment datetime(4), stamp timestamp(6) null, yr year,
    doc json, bits bit(10), kind enum('x', 'y'), some set('p', 'q'), place point,
    zero int(8) zerofill, twice bigint generated always as (small * 2) stored,
    primary key (`Id ``x`` t.`, `k y`))"#;

const MYSQL_VALUES: &[&str] = &[
    r#"(1, 'a', 1, 1, 1.5, 0.1, 0.1, 'é🦦\\ \t', 'ab', 'é', 'ab', x'00ff', x'00ff5c27',
        '2020-02-29', '10:00:00.123', '2020-01-01 10:00:00.1234', '2020-06-01 10:00:00.123456',
        2020, '{"b": 1.0, "a": [100]}', b'101', 'x', 'p,q', point(1, 2), 7)"#,
    r#"(18446744073709551615, 'b', -128, -32768, 12345678901234567890123456789012345.1234, -3.40282346e38,
        1.7976931348623157e308, '', '', '', '', '', '', '0000-00-00', '-838:59:59',
        '0000-00-00 00:00:00', '1970-01-01 00:00:01', 0, 'null', b'0', 'y', '', null, 0)"#,
    r#"(0, '\n\t\\N', null, null, null, 1.1754944e-38, 2.2250738585072014e-308, '\\N', null, null,
        null, null, null, '2020-02-31', null, '9999-12-31 23:59:59.9999', null, 1901,
        '18446744073709551615', null, null, null, null, null)"#,
    r#"(1, 'c ', null, null, null, 16777217, 0.30000000000000004, 'x\0y', null, null, null, null, null, null, null,
        null, null, null, '"\\u0000"', null, null, null, null, null)"#,
];

/// Every type of a server, with names and values that want to break something.
#[test]
fn every_type_becomes_the_same() {
    for place in Place::all() {
        let schema = "compare \"q\" `t`. é";
        let quoted = place.connection.dialect().quote_identifier(schema);
        place.schema(&quoted);
        let (types, values) = match place.is_postgres() {
            true => (POSTGRES_TYPES, POSTGRES_VALUES),
            false => (MYSQL_TYPES, MYSQL_VALUES),
        };
        if place.is_postgres() {
            run(
                &place.session,
                &format!(
                    "create type {quoted}.mood as enum ('good', 'bad ''one'''); \
                     create domain {quoted}.price as numeric(10,2) check (value > 0)"
                ),
            );
        } else {
            run(
                &place.session,
                "set sql_mode = 'STRICT_ALL_TABLES,ALLOW_INVALID_DATES', time_zone = '+00:00'",
            );
        }
        let types = types.replace("SCHEMA", &quoted);
        let names = [
            ObjectName::new(schema, "a 'now'"),
            ObjectName::new(schema, "b; wanted"),
        ];
        let tables = names.each_ref().map(|name| {
            place
                .connection
                .dialect()
                .qualified_name(&name.schema, &name.name)
        });
        let pair = || TablePair::new(names[0].clone(), names[1].clone());
        // Every row the other way round: missing, there with the values of
        // another one, or too many.
        for round in 0..values.len() {
            let [a, b] = &tables;
            run(
                &place.session,
                &format!("drop table if exists {a}; drop table if exists {b}"),
            );
            run(
                &place.session,
                &format!("create table {a} {types}; create table {b} {types}"),
            );
            // The key and what goes with it.
            let split = |value: &str| -> (String, String) {
                let at = value.match_indices(',').nth(1).unwrap().0;
                (value[..at].to_owned(), value[at..].to_owned())
            };
            let insert = |table: &str, value: &str| {
                // The last column computes itself.
                let columns = place_columns(&place, table);
                run(
                    &place.session,
                    &format!("insert into {table} ({columns}) values {value}"),
                );
            };
            for (ix, value) in values.iter().enumerate() {
                let other = values[(ix + round) % values.len()];
                if ix != round {
                    insert(b, value);
                }
                if ix != (round + 1) % values.len() {
                    insert(a, &(split(value).0 + &split(other).1));
                }
            }
            let diff = compare(&place, &place, pair()).unwrap();
            assert_eq!(counts(&diff)[0], 1, "{:?}", counts(&diff));
            assert_eq!(counts(&diff)[2], 1);
            assert_eq!(counts(&diff)[1], if round == 0 { 0 } else { 2 });
            assert_eq!(diff.pair.notes, ["twice is computed and not compared."]);
            let done = sync(&place, vec![diff], &EVERYTHING, SyncOptions::default());
            let done = done.unwrap_or_else(|error| panic!("{error}"));
            assert_eq!((done.inserted, done.deleted, done.notes), (1, 1, vec![]));
            assert_same(&place, a, b);
            let diff = compare(&place, &place, pair()).unwrap();
            assert!(diff.is_same());
            assert_eq!(diff.same, values.len() as u64 - 1);
        }
        place.drop_schema(&quoted);
    }
}

fn place_columns(place: &Place, table: &str) -> String {
    let rows = fetch(
        &place.session,
        &format!("select * from {table} where 1 = 0"),
    )
    .unwrap();
    let columns = rows
        .columns()
        .iter()
        .filter(|column| column.name != "twice");
    let dialect = place.connection.dialect();
    columns
        .map(|column| dialect.quote_identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ")
}
