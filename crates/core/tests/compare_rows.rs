//! Comparing rows and making them the same, against real servers. What comes
//! out is checked by the servers themselves, not by the code that did it.

mod common;

use common::{fetch, place::Place, run};
use otterbase_core::{
    catalog::ObjectName,
    compare::{
        Comparison, RowChoice, RowState, Sync, SyncOptions, Synced, TableDiff, TablePair, TableSync,
    },
    transfer::{IfExists, JobError},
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

/// The same as a script.
fn script(place: &Place, diff: TableDiff) -> String {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.sql");
    let table = TableSync {
        diff,
        choice: EVERYTHING,
    };
    let sync = Sync {
        tables: vec![table],
        options: SyncOptions::default(),
    };
    let file = path.clone();
    place
        .work(move |connection, control| sync.export(connection, &file, IfExists::Fail, control))
        .unwrap();
    std::fs::read_to_string(&path).unwrap()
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
            if round % 2 == 0 {
                let done = sync(&place, vec![diff], &EVERYTHING, SyncOptions::default());
                let done = done.unwrap_or_else(|error| panic!("{error}"));
                assert_eq!((done.inserted, done.deleted, done.notes), (1, 1, vec![]));
            } else {
                let script = script(&place, diff);
                fetch(&place.session, &script).unwrap_or_else(|e| panic!("{e}\n{script}"));
            }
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

/// A few numbers that look random, but are the same in every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963);
        ((self.0 >> 33) as usize) % end
    }

    /// Texts that collations put in all kinds of orders, or find equal.
    fn text(&mut self) -> String {
        const PARTS: [&str; 20] = [
            "a", "A", "b", "B", "ä", "Ä", "ae", "z", "Z", "ß", "ss", "_", "-", "'", "\\", "é",
            "e\u{301}", "🦦", "1", "10",
        ];
        let length = 1 + self.below(4);
        (0..length)
            .map(|_| PARTS[self.below(PARTS.len())])
            .collect()
    }
}

/// The rows of a table by key, asked for one by one, without order.
fn contents(place: &Place, table: &str) -> std::collections::BTreeMap<String, (String, String)> {
    let hex = |column: &str| match place.is_postgres() {
        true => format!("encode(convert_to({column}, 'UTF8'), 'hex')"),
        false => format!("lower(hex(convert({column} using utf8mb4)))"),
    };
    let sql = format!(
        "select {}, n, {} from {table}",
        hex("k"),
        hex("coalesce(v, 'NULL')")
    );
    let rows = fetch(&place.session, &sql).unwrap();
    rows.iter()
        .map(|row| {
            (
                row.string(0).unwrap(),
                (row.string(1).unwrap(), row.string(2).unwrap()),
            )
        })
        .collect()
}

/// Text as a key, between servers that sort and compare it differently.
#[test]
fn rows_are_found_whatever_the_collation() {
    let places = Place::all();
    for (at, place) in places.iter().enumerate() {
        place.schema("compare_text");
        let types = match place.is_postgres() {
            // With the language's rules.
            true => "(k varchar(60) collate \"en-x-icu\" primary key, n int, v text)",
            // Every byte counts for the key, but not when it sorts by itself.
            false => {
                "(k varchar(60) character set utf8mb4 collate utf8mb4_bin primary key, n int, \
                      v text character set utf8mb4 collate utf8mb4_general_ci)"
            }
        };
        for table in ["a", "b"] {
            run(
                &place.session,
                &format!("create table compare_text.{table} {types}"),
            );
            let mut dice = Dice(at as u64 * 2 + u64::from(table == "b"));
            let dialect = place.connection.dialect();
            let mut keys = std::collections::BTreeSet::new();
            while keys.len() < 3000 {
                keys.insert(dice.text());
            }
            let rows = keys.iter().map(|key| {
                let (key, value) = (dialect.quote_literal(key), dice.text());
                let value = dialect.quote_literal(&value[..value.floor_char_boundary(2)]);
                format!("({key}, {}, {value})", dice.below(3))
            });
            let rows = rows.collect::<Vec<_>>().join(", ");
            run(
                &place.session,
                &format!("insert into compare_text.{table} values {rows}"),
            );
        }
    }
    for now in &places {
        for wanted in &places {
            let (old, new) = (
                contents(now, "compare_text.a"),
                contents(wanted, "compare_text.b"),
            );
            let missing = new.keys().filter(|key| !old.contains_key(*key)).count() as u64;
            let extra = old.keys().filter(|key| !new.contains_key(*key)).count() as u64;
            let changed = |(key, row): &(&String, &(String, String))| {
                old.get(*key).is_some_and(|old| old != *row)
            };
            let changed = new.iter().filter(changed).count() as u64;
            let table = |name: &str| ObjectName::new("compare_text", name);
            let pair = || TablePair::new(table("a"), table("b"));
            let diff = compare(now, wanted, pair()).unwrap();
            assert_eq!(counts(&diff), [missing, changed, extra]);
            assert!(missing > 100 && changed > 100 && extra > 100);
            let done = sync(now, vec![diff], &EVERYTHING, SyncOptions::default()).unwrap();
            assert_eq!(
                [done.inserted, done.updated, done.deleted],
                [missing, changed, extra]
            );
            assert_eq!(contents(now, "compare_text.a"), new);
            assert!(compare(now, wanted, pair()).unwrap().is_same());
            // For the next one, as different as before.
            run(
                &now.session,
                "delete from compare_text.a where n = 0; update compare_text.a set v = 'x' where n = 1; \
                 insert into compare_text.a select concat(k, '#'), n, v from compare_text.a",
            );
        }
    }
    places
        .iter()
        .for_each(|place| place.drop_schema("compare_text"));
}

/// A key that isn't one is an error, not a wrong result.
#[test]
fn rows_with_the_same_key_are_an_error() {
    for place in Place::all() {
        place.schema("compare_twice");
        run(
            &place.session,
            "create table compare_twice.a (id int, v int); create table compare_twice.b (id int, v int);
             insert into compare_twice.a values (1, 1), (null, 2);
             insert into compare_twice.b values (1, 2), (1, 3)",
        );
        let table = |name: &str| ObjectName::new("compare_twice", name);
        let mut pair = TablePair::new(table("a"), table("b"));
        let error = compare(&place, &place, pair.clone()).unwrap_err();
        assert!(error.message.contains("Choose the columns"), "{error}");
        pair.key = vec!["id".into()];
        let error = compare(&place, &place, pair.clone()).unwrap_err();
        assert!(error.message.contains("two rows with id = 1"), "{error}");
        // Both columns do, also with a row without a number.
        pair.key.push("v".into());
        let diff = compare(&place, &place, pair).unwrap();
        assert_eq!(counts(&diff), [2, 0, 2]);
        sync(&place, vec![diff], &EVERYTHING, SyncOptions::default()).unwrap();
        assert_same(&place, "compare_twice.a", "compare_twice.b");
        place.drop_schema("compare_twice");
    }
}

/// Tables that refer to each other, to themselves, and in a circle.
#[test]
fn foreign_keys_hold_and_nothing_goes_along_unseen() {
    for place in Place::all() {
        for schema in ["compare_now", "compare_new"] {
            place.schema(schema);
            let sql = "
                create table S.parent (id int primary key, name varchar(20) unique, top int,
                  constraint pt foreign key (top) references S.parent (id));
                create table S.child (id int primary key, parent int,
                  constraint cp foreign key (parent) references S.parent (id));
                create table S.other (id int primary key, parent int,
                  constraint op foreign key (parent) references S.parent (id) on delete cascade);";
            run(&place.session, &sql.replace('S', schema));
        }
        run(
            &place.session,
            "insert into compare_now.parent values (1, 'one', null), (2, 'two', 1), (3, 'three', 2);
             insert into compare_now.child values (1, 2), (2, 3);
             insert into compare_now.other values (1, 3);
             insert into compare_new.parent values (9, 'nine', null), (1, 'one', 9);
             insert into compare_new.parent values (4, 'two', 9), (5, 'five', 4);
             insert into compare_new.child values (1, 5), (3, 4)",
        );
        let pair = |name: &str| {
            TablePair::new(
                ObjectName::new("compare_now", name),
                ObjectName::new("compare_new", name),
            )
        };
        let diffs = |names: &[&str]| -> Vec<_> {
            names
                .iter()
                .map(|name| compare(&place, &place, pair(name)).unwrap())
                .collect()
        };
        let before = |place: &Place| {
            ["parent", "child", "other"].map(|name| {
                let sql = format!("select count(*), sum(id) from compare_now.{name}");
                let rows = fetch(&place.session, &sql).unwrap();
                let row = rows.iter().next().unwrap();
                (row.string(0), row.string(1))
            })
        };
        let was = before(&place);

        // A row of the third table would vanish, or be left alone.
        let error = sync(
            &place,
            diffs(&["parent", "child"]),
            &EVERYTHING,
            SyncOptions::default(),
        );
        let error = error.unwrap_err().message;
        assert!(
            error.contains("compare_now.other") && error.contains("othing was"),
            "{error}"
        );
        assert_eq!(before(&place), was);

        // Without deleting, a name that must be unique is taken.
        let error = sync(
            &place,
            diffs(&["child", "parent"]),
            &RowChoice::default(),
            SyncOptions::default(),
        );
        assert!(error.is_err());
        assert_eq!(before(&place), was);

        // The old row can't go before the child refers to a new one, and that
        // can't come before the old one gives its name away. Only a server
        // that waits with its checks gets out of there.
        if place.is_postgres() {
            let all = diffs(&["parent", "child", "other"]);
            let error = sync(&place, all, &EVERYTHING, SyncOptions::default()).unwrap_err();
            assert!(error.message.contains("violates foreign key"), "{error}");
            assert_eq!(before(&place), was);
            run(
                &place.session,
                "update compare_new.parent set name = 'four' where id = 4",
            );
        }

        // Children first, or parents first: it doesn't matter.
        for names in [["child", "parent", "other"], ["parent", "other", "child"]] {
            run(&place.session, "begin");
            run(&place.session, "rollback");
            let done = sync(&place, diffs(&names), &EVERYTHING, SyncOptions::default());
            let done = done.unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(done.notes, [""; 0]);
            for name in names {
                assert_same(
                    &place,
                    &format!("compare_now.{name}"),
                    &format!("compare_new.{name}"),
                );
            }
        }

        // Allowed, the third one follows.
        run(
            &place.session,
            "insert into compare_now.parent values (70, 'x', null); insert into compare_now.other values (70, 70)",
        );
        let options = SyncOptions {
            may_cascade: true,
            ..SyncOptions::default()
        };
        sync(&place, diffs(&["parent"]), &EVERYTHING, options).unwrap();
        for name in ["parent", "other"] {
            assert_same(
                &place,
                &format!("compare_now.{name}"),
                &format!("compare_new.{name}"),
            );
        }
        for schema in ["compare_now", "compare_new"] {
            place.drop_schema(schema);
        }
    }
}

/// Whatever goes wrong, nothing has changed.
#[test]
fn changes_since_then_and_values_that_do_not_fit_change_nothing() {
    for place in Place::all() {
        place.schema("compare_stop");
        run(
            &place.session,
            "create table compare_stop.a (id int primary key, v varchar(5), n decimal(5,2), t text);
             create table compare_stop.b (id int primary key, v varchar(50), n decimal(12,6), t text);
             insert into compare_stop.a values (1, 'a', 1, 'x'), (2, 'b', 2, 'x'), (3, 'c', 3, 'x');
             insert into compare_stop.b values (2, 'b', 2, 'y'), (3, 'c', 3.000, 'x'), (4, 'd', 4, 'x')",
        );
        let table = |name: &str| ObjectName::new("compare_stop", name);
        let pair = || TablePair::new(table("a"), table("b"));
        let now = || {
            let rows = fetch(&place.session, "select * from compare_stop.a order by id").unwrap();
            let rows = rows
                .iter()
                .map(|row| (0..4).map(|ix| row.string(ix)).collect::<Vec<_>>());
            rows.collect::<Vec<_>>()
        };
        for change in [
            "update compare_stop.a set v = 'z' where id = 2",
            "delete from compare_stop.a where id = 1",
            "insert into compare_stop.a values (4, null, null, null)",
        ] {
            let diff = compare(&place, &place, pair()).unwrap();
            assert_eq!(counts(&diff), [1, 1, 1]);
            assert_eq!(
                diff.alike[2], 2,
                "3 and 3.000 are the same, and are counted"
            );
            run(&place.session, change);
            let was = now();
            let error = sync(&place, vec![diff], &EVERYTHING, SyncOptions::default());
            let error = error.unwrap_err().message;
            assert!(error.contains("Somebody changed"), "{error}");
            assert_eq!(now(), was);
            run(
                &place.session,
                "delete from compare_stop.a; insert into compare_stop.a values \
                 (1, 'a', 1, 'x'), (2, 'b', 2, 'x'), (3, 'c', 3, 'x')",
            );
        }

        run(
            &place.session,
            "insert into compare_stop.b values (5, 'too long', 0, ''), (6, 'e', 0.005, ''), (7, 'f', 1000, '')",
        );
        let diff = compare(&place, &place, pair()).unwrap();
        let was = now();
        let error = sync(&place, vec![diff], &EVERYTHING, SyncOptions::default());
        let error = error.unwrap_err().message;
        for part in [
            "3 rows of compare_stop.a",
            "id = 5: v is longer than 5 characters",
            "id = 6: n has more than 2 digits after",
            "id = 7: n has more than 3 digits before",
        ] {
            assert!(error.contains(part), "{error}");
        }
        assert_eq!(now(), was);

        // Without these rows, it works.
        let diff = compare(&place, &place, pair()).unwrap();
        let rows = diff.rows.read(None, 0, 100).unwrap();
        let except = rows.iter().filter(|(_, row)| {
            row.wanted
                .first()
                .is_some_and(|id| matches!(id.as_deref(), Some("5" | "6" | "7")))
        });
        let choice = RowChoice {
            except: except.map(|(id, _)| *id).collect(),
            delete: false,
            ..RowChoice::default()
        };
        assert_eq!(choice.except.len(), 3);
        let done = sync(&place, vec![diff], &choice, SyncOptions::default()).unwrap();
        assert_eq!((done.inserted, done.updated, done.deleted), (1, 1, 0));
        let ids: Vec<_> = now()
            .into_iter()
            .map(|row| row[0].clone().unwrap())
            .collect();
        assert_eq!(ids, ["1", "2", "3", "4"]);
        // What was the same is still written as it was.
        assert_eq!(now()[2][2].as_deref(), Some("3.00"));
        place.drop_schema("compare_stop");
    }
}

#[test]
fn triggers_and_numbers_are_looked_after() {
    for place in Place::all() {
        place.schema("compare_after");
        let is_postgres = place.is_postgres();
        let id = match is_postgres {
            true => "int generated always as identity primary key",
            false => "int auto_increment primary key",
        };
        run(
            &place.session,
            &format!(
                "create table compare_after.a (id {id}, v varchar(20));
                 create table compare_after.b (id {id}, v varchar(20));
                 insert into compare_after.b (v) values ('one'), ('two'), ('three')"
            ),
        );
        run(
            &place.session,
            match is_postgres {
                true => {
                    "create function compare_after.f() returns trigger language plpgsql as \
                         'begin new.v = upper(new.v); return new; end'; \
                         create trigger loud before insert on compare_after.a for each row \
                         execute function compare_after.f()"
                }
                false => {
                    "create trigger compare_after.loud before insert on compare_after.a \
                          for each row set new.v = upper(new.v)"
                }
            },
        );
        let table = |name: &str| ObjectName::new("compare_after", name);
        let pair = || TablePair::new(table("a"), table("b"));
        let diff = compare(&place, &place, pair()).unwrap();
        let mut options = SyncOptions {
            without_triggers: true,
            ..SyncOptions::default()
        };
        // Only PostgreSQL can do that, and others don't pretend to.
        let diff = match is_postgres {
            true => diff,
            false => {
                let error = sync(&place, vec![diff], &EVERYTHING, options.clone()).unwrap_err();
                assert!(error.message.contains("triggers"), "{error}");
                let rows = fetch(&place.session, "select id from compare_after.a").unwrap();
                assert_eq!(rows.iter().count(), 0);
                options.without_triggers = false;
                compare(&place, &place, pair()).unwrap()
            }
        };
        let done = sync(&place, vec![diff], &EVERYTHING, options).unwrap();
        match is_postgres {
            true => assert_eq!(done.notes, [""; 0]),
            false => assert!(
                done.notes[0].contains("Triggers changed 3"),
                "{:?}",
                done.notes
            ),
        }
        let diff = compare(&place, &place, pair()).unwrap();
        assert_eq!(diff.is_same(), is_postgres);
        // The next number is a new one, and the trigger works again.
        run(
            &place.session,
            "insert into compare_after.a (v) values ('four')",
        );
        let rows = fetch(&place.session, "select v from compare_after.a where id = 4").unwrap();
        assert_eq!(rows.iter().next().unwrap().text(0), "FOUR");
        // Numbers never go back.
        if is_postgres {
            run(
                &place.session,
                "alter table compare_after.a alter id restart with 100; \
                 insert into compare_after.a (v) values ('x'); delete from compare_after.a where id = 2",
            );
            let diff = compare(&place, &place, pair()).unwrap();
            sync(&place, vec![diff], &EVERYTHING, SyncOptions::default()).unwrap();
            run(
                &place.session,
                "insert into compare_after.a (v) values ('last')",
            );
            let rows = fetch(&place.session, "select max(id) from compare_after.a").unwrap();
            assert_eq!(rows.iter().next().unwrap().text(0), "101");
        }
        place.drop_schema("compare_after");
    }
}
