//! Copying tables between servers of every kind. What arrives is checked by the
//! servers themselves, not by the code that copied it.

mod common;

use common::{block_on, fetch, place::Place, run};
use otterbase_core::{
    catalog::ObjectName,
    compare::{Comparison, Copied, CopyPlan, CopyTable, CopyTables, IfThere, OnMisfit, TablePair},
    transfer::{ErrorKind, JobError, Running},
};

fn plan(from: &Place, to: &Place, job: &CopyTables) -> Result<CopyPlan, JobError> {
    let (from, job) = (from.connection.clone(), job.clone());
    to.work(move |to, control| job.plan(&from, to, control))
}

fn copy(from: &Place, to: &Place, job: &CopyTables) -> Result<Copied, JobError> {
    let (from, job) = (from.connection.clone(), job.clone());
    to.work(move |to, control| job.plan(&from, to, control)?.run(&from, to, control))
}

fn one(from: (&str, &str), to: (&str, &str)) -> CopyTables {
    CopyTables::new(vec![CopyTable::new(
        ObjectName::new(from.0, from.1),
        ObjectName::new(to.0, to.1),
    )])
}

fn rows(place: &Place, sql: &str) -> Vec<Vec<Option<String>>> {
    let rows = fetch(&place.session, sql).unwrap_or_else(|error| panic!("{error}\n{sql}"));
    let columns = rows.columns().len();
    let cells = rows
        .iter()
        .map(|row| (0..columns).map(|ix| row.string(ix)).collect());
    cells.collect()
}

fn texts(place: &Place, sql: &str) -> Vec<String> {
    let cells = rows(place, sql).into_iter().flatten();
    cells.map(|cell| cell.unwrap_or("NULL".into())).collect()
}

/// Rows of `a` that `b` doesn't have, and the other way round, as the server
/// sees it. Numbers without a size and JSON have more than one way to write the
/// same value, all others are compared down to the last byte. MariaDB has no
/// `-0`, so that is 0 after a stay there.
fn assert_same(place: &Place, a: &str, b: &str, what: &str) {
    if place.is_postgres() {
        let has_no_minus = what.contains("MariaDB");
        let sql = format!(
            "select string_agg(case when format_type(atttypid, atttypmod) = 'numeric' \
             then format('trim_scale(%I)::text', attname) \
             when atttypid in ('json'::regtype, 'jsonb'::regtype) then format('%I::jsonb', attname) \
             when {has_no_minus} and atttypid in ('real'::regtype, 'float8'::regtype) \
             then format('(%I + 0)::text', attname) \
             else format('%I::text', attname) end, ', ' order by attnum) \
             from pg_attribute where attrelid = '{a}'::regclass and attnum > 0"
        );
        let columns = &texts(place, &sql)[0];
        for (a, b) in [(a, b), (b, a)] {
            let sql = format!("select {columns} from {a} except all select {columns} from {b}");
            assert_eq!(texts(place, &sql), [""; 0], "{what}: only in {a}");
        }
    } else {
        let sum =
            |table: &str| rows(place, &format!("checksum table {table} extended"))[0][1].clone();
        assert_eq!(sum(a), sum(b), "{what}: {a} and {b}");
    }
}

const POSTGRES_TYPES: &str = r#"(
    "Id ""x"" `t`." int primary key, big bigint, flag boolean, small smallint,
    exact numeric, money numeric(12,3), cash money, single real, double double precision,
    note text, short varchar(7), fixed char(5), bytes bytea, day date, clock time(3), zoned timetz,
    moment timestamp(4), stamp timestamptz, span interval, doc json, docb jsonb, id uuid,
    bits bit(4), more varbit, list int[], words text[], spot point, net inet, range int4range,
    x xml, mood copy_from.mood, price copy_from.price)"#;

const POSTGRES_VALUES: &[&str] = &[
    r#"(1, 1, true, 1, 1.50, 1.5, 12.34, 0.1, 0.1, E'é🦦\\ \t', 'ab', 'ab', '\x00ff', '2020-02-29',
        '10:00:00.123', '10:00+02', '2020-01-01 10:00:00.1234', '2020-06-01 10:00:00.123456+02',
        '1 day 25 hours', '{"b": 1.5, "a" : [1e2]}', '{"b": 1.5}',
        'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '0101', '1', '{1,null}', '{"a,b","\"",""}',
        '(1.5,2)', '10.0.0.1/8', '[1,5)', '<a>x</a>', 'good', 5.50)"#,
    r#"(2, -9223372036854775808, false, -32768, -0.001, -0.001, -1234567.89, 3.4028235e38,
        5e-324, '', '', '', '\x', '1000-01-01', '00:00', '00:00-12', '1000-01-01',
        '9999-12-31 23:59:59.999999+00', '-1 mon', 'null', 'null', null, '0000', '', '{}', '{}',
        null, '::1', 'empty', '', 'bad ''one''', 0.01)"#,
    r#"(3, 9223372036854775807, null, 32767, 12345678901234567890123456789.123456789, null, null,
        1e-38, 1.7976931348623157e308, E'\n\t\\N', '\N', 'ä', '\x5c27', null, null, null, null,
        null, null, '[]', '{}', null, null, null, null, null, null, null, null, null, null, null)"#,
    r#"(4, null, null, null, 0, 0, 0, '-0', '-0', 'NULL', 'ß🦦', null, null, null, null, null, null,
        null, null, null, null, null, null, null, null, null, null, null, null, null, null, null)"#,
];

/// Rows that only other Postgres servers can hold, and how the message starts.
const POSTGRES_ONLY: &[(&str, &str, &str)] = &[
    ("exact", "'NaN'", "exact"),
    ("exact", "1e40", "exact"),
    ("exact", "1e-31", "exact"),
    ("single", "'NaN'", "single"),
    ("double", "'-Infinity'", "double"),
    ("day", "'0044-03-15 BC'", "day"),
    ("day", "'infinity'", "day"),
    ("clock", "'24:00'", ""),
    ("moment", "'10000-01-01'", "moment"),
    ("stamp", "'-infinity'", "stamp"),
];

const MYSQL_TYPES: &str = r#"(
    `Id "x" ``t``.` int primary key, big bigint unsigned, flag tinyint(1), tiny tinyint,
    utiny tinyint unsigned, small smallint, usmall smallint unsigned, medium mediumint unsigned,
    uint int unsigned, exact decimal(65,30), money decimal(12,3), single float, `double` double,
    note text character set utf8mb4, short varchar(7) character set utf8mb4,
    fixed char(5) character set utf8mb4, latin varchar(20) character set latin1, bin binary(4),
    vary varbinary(9), bytes blob, day date, clock time(3), moment datetime(4),
    stamp timestamp(6) null, yr year, doc json, bits bit(10), kind enum('x', 'y''s'),
    some set('p', 'q'))"#;

const MYSQL_VALUES: &[&str] = &[
    r#"(1, 1, 1, 1, 1, 1, 1, 1, 1, 1.5, 1.5, 0.1, 0.1, 'é🦦\\ \t', 'ab', 'ab', 'é', 'ab', x'00ff',
        x'00ff5c27', '2020-02-29', '10:00:00.123', '2020-01-01 10:00:00.1234',
        '2020-06-01 10:00:00.123456', 2020, '{"b": 1.5, "a": [100]}', b'101', 'x', 'p,q')"#,
    r#"(2, 18446744073709551615, -128, -128, 255, -32768, 65535, 16777215, 4294967295,
        12345678901234567890123456789012345.1234, -0.001, -3.40282346e38,
        1.7976931348623157e308, '', '', '', '', '', '', '', '1000-01-01', '00:00:00',
        '1000-01-01 00:00:00', '1970-01-01 00:00:01', 1901, 'null', b'0', 'y''s', '')"#,
    r#"(3, 0, 127, null, null, null, null, null, null, null, null, 1.1754944e-38,
        2.2250738585072014e-308, '\n\t\\N', '\\N', null, null, null, null, null, null, '23:59:59.999',
        '9999-12-31 23:59:59.9999', null, 0, '[]', b'1111111111', null, null)"#,
];

const MYSQL_ONLY: &[(&str, &str, &str)] = &[
    ("day", "'0000-00-00'", "day"),
    ("day", "'2020-02-31'", "day"),
    ("moment", "'0000-00-00 00:00:00'", "moment"),
    ("clock", "'-838:59:59'", "clock"),
    ("clock", "'24:00:01'", "clock"),
    ("note", "'x\\0y'", "note"),
    ("doc", "'\"\\\\u0000\"'", "ERROR: unsupported"),
];

/// A column, a value, and what becomes of it elsewhere.
type Hard = &'static [(&'static str, &'static str, &'static str)];

/// Types, values, values that only this server has, and the name of the key.
fn own_types(place: &Place) -> (&'static str, &'static [&'static str], Hard, &'static str) {
    match place.is_postgres() {
        true => (
            POSTGRES_TYPES,
            POSTGRES_VALUES,
            POSTGRES_ONLY,
            r#""Id ""x"" `t`.""#,
        ),
        false => (MYSQL_TYPES, MYSQL_VALUES, MYSQL_ONLY, r#"`Id "x" ``t``.`"#),
    }
}

fn make_source(place: &Place) {
    place.schema("copy_from");
    if place.is_postgres() {
        run(
            &place.session,
            "create type copy_from.mood as enum ('good', 'bad ''one'''); \
             create domain copy_from.price as numeric(10,2) check (value > 0)",
        );
    } else {
        run(
            &place.session,
            "set sql_mode = 'STRICT_ALL_TABLES,ALLOW_INVALID_DATES', time_zone = '+00:00'",
        );
    }
    let (types, values, only, key) = own_types(place);
    run(
        &place.session,
        &format!(
            "create table copy_from.a {types}; create table copy_from.hard {types}; \
             insert into copy_from.a values {}",
            values.join(", ")
        ),
    );
    for (ix, (column, value, _)) in only.iter().enumerate() {
        run(
            &place.session,
            &format!(
                "insert into copy_from.hard ({key}, {column}) values ({}, {value})",
                ix + 1
            ),
        );
    }
}

/// Every type from everywhere to everywhere, and back into the types it had.
#[test]
fn every_type_goes_there_and_back() {
    let places = Place::all();
    places.iter().for_each(make_source);
    for from in &places {
        let (types, values, only, key) = own_types(from);
        for to in &places {
            let name = |place: &Place| place.connection.server().version.clone();
            let what = format!("{} to {}", name(from), name(to));
            to.schema("copy_mid");
            let is_same = from.is_postgres() == to.is_postgres();
            let there = one(("copy_from", "a"), ("copy_mid", "a \"b\" `c`"));
            let done = copy(from, to, &there).unwrap_or_else(|error| panic!("{what}: {error}"));
            assert_eq!((done.rows, done.bad), (values.len() as u64, 0), "{what}");
            assert_eq!(done.notes, [""; 0], "{what}");
            run(
                &from.session,
                &format!(
                    "drop table if exists copy_from.back; create table copy_from.back {types}"
                ),
            );
            let mut back = one(("copy_mid", "a \"b\" `c`"), ("copy_from", "back"));
            back.if_there = IfThere::Append;
            let done =
                copy(to, from, &back).unwrap_or_else(|error| panic!("{what}, back: {error}"));
            assert_eq!((done.rows, done.bad), (values.len() as u64, 0), "{what}");
            if name(from).contains("MariaDB") && !name(to).contains("MariaDB") {
                // JSON is text here, and only here.
                run(
                    &from.session,
                    "update copy_from.a set doc = json_normalize(doc); \
                     update copy_from.back set doc = json_normalize(doc)",
                );
            }
            assert_same(from, "copy_from.a", "copy_from.back", &what);
            if !is_same {
                in_the_middle(from, to, &what);
            }

            // What doesn't fit is said, never changed.
            let hard = one(("copy_from", "hard"), ("copy_mid", "hard"));
            if is_same {
                let done = copy(from, to, &hard).unwrap_or_else(|error| panic!("{what}: {error}"));
                assert_eq!((done.rows, done.bad), (only.len() as u64, 0), "{what}");
                continue;
            }
            let refused: Vec<_> = only
                .iter()
                .filter(|(.., column)| !column.is_empty())
                .collect();
            let error = copy(from, to, &hard).unwrap_err().to_string();
            for (_, value, column) in &refused {
                assert!(
                    error.contains(&format!(": {column} ")),
                    "{what}: {column} {value}\n{error}"
                );
            }
            let left = "select count(*) from information_schema.tables \
                        where table_schema = 'copy_mid' and table_name <> 'a \"b\" `c`'";
            assert_eq!(texts(to, left), ["0"], "{what}");
            let mut lenient = hard.clone();
            lenient.on_misfit = OnMisfit::LeaveOut;
            let done = copy(from, to, &lenient).unwrap_or_else(|error| panic!("{what}: {error}"));
            assert_eq!(
                done.bad,
                refused.len() as u64,
                "{what}: {:#?}",
                done.examples
            );
            // The others are right.
            run(
                &from.session,
                &format!(
                    "drop table if exists copy_from.back; create table copy_from.back {types}; \
                     drop table if exists copy_from.kept; create table copy_from.kept {types}"
                ),
            );
            back.tables[0].from = ObjectName::new("copy_mid", "hard");
            copy(to, from, &back).unwrap_or_else(|error| panic!("{what}, back: {error}"));
            run(
                &from.session,
                &format!(
                    "insert into copy_from.kept select * from copy_from.hard \
                     where {key} in (select {key} from copy_from.back)"
                ),
            );
            assert_eq!(
                texts(from, "select count(*) from copy_from.kept"),
                [done.rows.to_string()]
            );
            assert_same(from, "copy_from.kept", "copy_from.back", &what);
        }
    }
    for place in &places {
        place.drop_schema("copy_from");
        place.drop_schema("copy_mid");
    }
}

/// An error that takes itself back on the way home would go unnoticed, so this
/// looks at the values where they arrived.
fn in_the_middle(from: &Place, to: &Place, what: &str) {
    let table = to
        .connection
        .dialect()
        .qualified_name("copy_mid", "a \"b\" `c`");
    let sql = match from.is_postgres() {
        true => format!(
            "select big, flag, exact, cash, hex(note), hex(bytes), day, moment, stamp, id, \
             hex(fixed), mood, json_extract(docb, '$.b') from {table} where big = 1"
        ),
        false => format!(
            "select big, flag, exact, trim_scale(money), encode(convert_to(note, 'UTF8'), 'hex'), \
             encode(bytes, 'hex'), day, moment, stamp at time zone 'UTC', yr, \
             encode(convert_to(latin, 'UTF8'), 'hex'), kind, doc->'b', bits, \"some\", \
             encode(bin, 'hex') from {table} where big = 1"
        ),
    };
    let wanted: &[&str] = match from.is_postgres() {
        true => &[
            "1",
            "1",
            "1.500000000000000000000000000000",
            "12.34",
            "C3A9F09FA6A65C2009",
            "00FF",
            "2020-02-29",
            "2020-01-01 10:00:00.1234",
            "2020-06-01 08:00:00.123456",
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
            "6162",
            "good",
            "1.5",
        ],
        false => &[
            "1",
            "1",
            "1.500000000000000000000000000000",
            "1.5",
            "c3a9f09fa6a65c2009",
            "00ff5c27",
            "2020-02-29",
            "2020-01-01 10:00:00.1234",
            "2020-06-01 10:00:00.123456",
            "2020",
            "c3a9",
            "x",
            "1.5",
            "0000000101",
            "p,q",
            "61620000",
        ],
    };
    assert_eq!(texts(to, &sql), wanted, "{what}");
}

/// Keys, defaults, counters and references are there afterwards, which the
/// servers prove by using them.
#[test]
fn tables_work_as_before() {
    let places = Place::all();
    for place in &places {
        place.schema("copy_shop");
        run(
            &place.session,
            match place.is_postgres() {
                true => {
                    "create table copy_shop.customers (id int generated by default as identity \
                     primary key, mail varchar(60) not null, note text default 'it''s \\ new', \
                     made timestamp(0) not null default now(), active boolean not null default true, \
                     score numeric(5,2) default 1.50, code varchar(9), check (score < 100)); \
                     create unique index mail on copy_shop.customers (mail); \
                     comment on table copy_shop.customers is 'Who''s buying'; \
                     comment on column copy_shop.customers.mail is 'One \\ each'; \
                     create table copy_shop.orders (id bigserial primary key, customer int not null \
                     references copy_shop.customers on delete cascade, parent bigint, sum int not null); \
                     create index \"by sum\" on copy_shop.orders (sum desc, customer); \
                     alter table copy_shop.orders add foreign key (parent) references copy_shop.orders;"
                }
                false => {
                    "create table copy_shop.customers (id int auto_increment primary key, \
                     mail varchar(60) character set utf8mb4 not null comment 'One \\\\ each', \
                     note varchar(90) character set utf8mb4 default 'it''s \\\\ new', \
                     made datetime not null default current_timestamp, \
                     active tinyint(1) not null default 1, score decimal(5,2) default 1.50, \
                     code varchar(9), unique key mail (mail), check (score < 100)) \
                     comment 'Who''s buying'; \
                     create table copy_shop.orders (id bigint auto_increment primary key, \
                     customer int not null, parent bigint, sum int not null, \
                     key `by sum` (sum desc, customer), \
                     foreign key (customer) references copy_shop.customers (id) on delete cascade, \
                     foreign key (parent) references copy_shop.orders (id))"
                }
            },
        );
        run(
            &place.session,
            "insert into copy_shop.customers (id, mail) values (5, 'a@b'), (41, 'c@d'); \
             insert into copy_shop.orders (id, customer, parent, sum) \
             values (1, 5, null, 10), (8, 41, null, 30); \
             insert into copy_shop.orders (id, customer, parent, sum) values (7, 41, 8, 20)",
        );
    }
    for from in &places {
        for to in &places {
            let name = |place: &Place| place.connection.server().version.clone();
            let what = format!("{} to {}", name(from), name(to));
            to.schema("copy_new");
            let table = |name: &str| {
                CopyTable::new(
                    ObjectName::new("copy_shop", name),
                    ObjectName::new("copy_new", name),
                )
            };
            // The wrong way round on purpose.
            let mut job = CopyTables::new(vec![table("orders"), table("customers")]);
            // Again, over what is there.
            for if_there in [IfThere::Fail, IfThere::Replace, IfThere::Empty] {
                job.if_there = if_there;
                let done =
                    copy(from, to, &job).unwrap_or_else(|e| panic!("{what}, {if_there:?}: {e}"));
                assert_eq!((done.rows, done.bad), (5, 0), "{what}");
                assert!(
                    !done.notes.iter().any(|note| note.contains("couldn't")),
                    "{:?}",
                    done.notes
                );
            }
            let same = from.connection.server().version == to.connection.server().version;
            let notes = plan(from, to, &{
                let mut job = job.clone();
                job.if_there = IfThere::Replace;
                job
            });
            let notes: Vec<_> = notes
                .unwrap()
                .tables
                .into_iter()
                .flat_map(|table| table.notes)
                .collect();
            let rules = notes
                .iter()
                .filter(|note| note.starts_with("The rule "))
                .count();
            assert_eq!(rules, usize::from(!same), "{what}: {notes:#?}");
            assert_eq!(notes.len(), rules, "{what}: {notes:#?}");

            let new = "insert into copy_new.customers (mail) values ('new')";
            run(&to.session, new);
            let sql = "select id, note, active, score from copy_new.customers where mail = 'new'";
            let row = texts(to, sql);
            let active = if to.is_postgres() && from.is_postgres() {
                "t"
            } else {
                "1"
            };
            assert_eq!(row, ["42", "it's \\ new", active, "1.50"], "{what}");
            run(
                &to.session,
                "insert into copy_new.orders (customer, sum) values (41, 1)",
            );
            assert_eq!(
                texts(to, "select max(id) from copy_new.orders"),
                ["9"],
                "{what}"
            );
            let error = fetch(&to.session, new).err();
            assert!(error.is_some(), "{what}: the mail is unique");
            let orphan = "insert into copy_new.orders (customer, sum) values (99, 1)";
            assert!(
                fetch(&to.session, orphan).is_err(),
                "{what}: customers must exist"
            );
            let parent = "insert into copy_new.orders (customer, parent, sum) values (5, 99, 1)";
            assert!(
                fetch(&to.session, parent).is_err(),
                "{what}: parents must exist"
            );
            run(&to.session, "delete from copy_new.customers where id = 41");
            assert_eq!(
                texts(to, "select count(*) from copy_new.orders"),
                ["1"],
                "{what}"
            );
            let comment = match to.is_postgres() {
                true => {
                    "select obj_description('copy_new.customers'::regclass), \
                     col_description('copy_new.customers'::regclass, 2)"
                }
                false => {
                    "select table_comment, (select column_comment from information_schema.columns \
                     where table_schema = 'copy_new' and table_name = 'customers' \
                     and column_name = 'mail') from information_schema.tables \
                     where table_schema = 'copy_new' and table_name = 'customers'"
                }
            };
            assert_eq!(
                texts(to, comment),
                ["Who's buying", "One \\ each"],
                "{what}"
            );
            let index = match to.is_postgres() {
                true => {
                    "select count(*) from pg_indexes where schemaname = 'copy_new' \
                     and indexdef like '%(sum DESC, customer)%'"
                }
                false => {
                    "select count(*) from information_schema.statistics where \
                     table_schema = 'copy_new' and index_name = 'by sum'"
                }
            };
            let count = if to.is_postgres() { "1" } else { "2" };
            assert_eq!(texts(to, index), [count], "{what}");
        }
    }
    for place in &places {
        place.drop_schema("copy_shop");
        place.drop_schema("copy_new");
    }
}

/// They would be useless as text.
#[test]
fn shapes_stay_shapes_between_mysql_and_mariadb() {
    let places = Place::all();
    let places: Vec<_> = places.iter().filter(|place| !place.is_postgres()).collect();
    for from in &places {
        from.schema("copy_shapes");
        run(
            &from.session,
            "create table copy_shapes.a (id int primary key, spot point, area polygon not null, \
             more geometrycollection, any_kind geometry); \
             insert into copy_shapes.a values (1, st_geomfromtext('point(9.7 47.4)', 4326), \
             st_geomfromtext('polygon((0 0,1 0,1 1,0 0))'), \
             st_geomfromtext('geometrycollection(point(1 2))'), null)",
        );
    }
    let read = "select column_type from information_schema.columns \
                where table_schema = 'copy_shapes_new' order by ordinal_position limit 1, 2";
    let sql = "select st_srid(spot), hex(st_aswkb(area)), st_astext(more), any_kind \
               from copy_shapes";
    for from in &places {
        for to in &places {
            to.schema("copy_shapes_new");
            let job = one(("copy_shapes", "a"), ("copy_shapes_new", "a"));
            assert_eq!(copy(from, to, &job).unwrap().rows, 1);
            assert_eq!(texts(to, read), ["point", "polygon"]);
            let (old, new) = (format!("{sql}.a"), format!("{sql}_new.a"));
            assert_eq!(texts(from, &old), texts(to, &new));
            to.drop_schema("copy_shapes_new");
        }
    }
    for place in &places {
        place.drop_schema("copy_shapes");
    }
}

/// Keys of MySQL are often larger than what counts up elsewhere, and whatever
/// refers to them needs the same type.
#[test]
fn unsigned_keys_can_be_referred_to() {
    let places = Place::all();
    let to = places.iter().find(|place| place.is_postgres()).unwrap();
    for from in places.iter().filter(|place| !place.is_postgres()) {
        from.schema("copy_unsigned");
        run(
            &from.session,
            "create table copy_unsigned.a (id bigint unsigned auto_increment primary key, \
             up bigint unsigned, other bigint unsigned, foreign key (up) references copy_unsigned.a (id)); \
             create table copy_unsigned.b (a bigint unsigned primary key, \
             foreign key (a) references copy_unsigned.a (id)); \
             create table copy_unsigned.c (b bigint unsigned, \
             foreign key (b) references copy_unsigned.b (a)); \
             insert into copy_unsigned.a values (1, null, 18446744073709551615), (2, 1, null); \
             insert into copy_unsigned.b values (2); insert into copy_unsigned.c values (2)",
        );
        to.schema("copy_unsigned");
        let table = |name: &str| {
            let name = ObjectName::new("copy_unsigned", name);
            CopyTable::new(name.clone(), name)
        };
        let job = CopyTables::new(["a", "b", "c"].map(table).to_vec());
        assert_eq!(copy(from, to, &job).unwrap().rows, 4);
        let sql = "select count(*) from pg_constraint where contype = 'f' \
                   and connamespace = 'copy_unsigned'::regnamespace";
        assert_eq!(texts(to, sql), ["3"]);
        from.drop_schema("copy_unsigned");
        to.drop_schema("copy_unsigned");
    }
}

/// Whatever goes wrong, the old table stays as it was, and nothing else is
/// left behind.
#[test]
fn a_failed_copy_changes_nothing() {
    let places = Place::all();
    for place in &places {
        place.schema("copy_fail");
        let text = if place.is_postgres() {
            "text"
        } else {
            "longtext character set utf8mb4"
        };
        run(
            &place.session,
            &format!(
                "create table copy_fail.a (id int primary key, v {text}); \
                 insert into copy_fail.a values (1, 'short'), (2, 'far too long'), (3, 'ok'); \
                 create table copy_fail.b (id int primary key, v {text}); \
                 insert into copy_fail.b values (1, 'mine'), (9, 'other'); \
                 create table copy_fail.c (id int primary key, b int, \
                 constraint to_b foreign key (b) references copy_fail.b (id))"
            ),
        );
    }
    let tables = "select table_name from information_schema.tables \
                  where table_schema = 'copy_fail' order by 1";
    let mine = "select id, v from copy_fail.b order by id";
    for from in &places {
        for to in &places {
            let mut job = one(("copy_fail", "a"), ("copy_fail", "b"));
            let message = |job: &CopyTables| copy(from, to, job).unwrap_err().to_string();
            assert!(message(&job).contains("is there already"));
            // Another table refers to it.
            job.if_there = IfThere::Replace;
            assert!(
                message(&job).contains("copy_fail.c refers to it"),
                "{}",
                message(&job)
            );
            // The same number twice, after others went in.
            job.if_there = IfThere::Append;
            let error = message(&job);
            assert!(
                error.contains("nothing was copied") && error.contains("id = 1"),
                "{error}"
            );
            assert_eq!(texts(to, mine), ["1", "mine", "9", "other"]);
            // A value that doesn't fit into the type that was chosen.
            run(&to.session, "alter table copy_fail.c drop constraint to_b");
            job.if_there = IfThere::Replace;
            job.tables[0].types = vec![("v".into(), "varchar(5)".into())];
            let error = message(&job);
            assert!(error.contains("id = 2: v "), "{error}");
            assert_eq!(texts(to, mine), ["1", "mine", "9", "other"]);
            assert_eq!(texts(to, tables), ["a", "b", "c"]);
            // Unless the user can do without the row.
            job.tables[0].to.name = "d".into();
            job.on_misfit = OnMisfit::LeaveOut;
            let done = copy(from, to, &job).unwrap();
            assert_eq!((done.rows, done.bad), (2, 1));
            assert_eq!(
                texts(to, "select id, v from copy_fail.d order by id"),
                ["1", "short", "3", "ok"]
            );
            run(
                &to.session,
                "drop table copy_fail.d; alter table copy_fail.c add constraint to_b \
                 foreign key (b) references copy_fail.b (id)",
            );
        }
    }
    places
        .iter()
        .for_each(|place| place.drop_schema("copy_fail"));
}

/// Cancelled in the middle of the rows, the old table is still there.
#[test]
fn a_cancelled_copy_leaves_nothing() {
    let places = Place::all();
    for place in &places {
        place.schema("copy_cancel");
        let digits = "(select 0 d union all select 1 union all select 2 union all select 3 \
                      union all select 4 union all select 5 union all select 6 union all select 7 \
                      union all select 8 union all select 9)";
        run(
            &place.session,
            &format!(
                "create table copy_cancel.a (id int primary key, v varchar(200)); \
                 insert into copy_cancel.a select a.d + 10 * b.d + 100 * c.d + 1000 * e.d \
                 + 10000 * f.d, repeat('x', 200) from {digits} a, {digits} b, {digits} c, \
                 {digits} e, {digits} f; \
                 create table copy_cancel.b (id int primary key); \
                 insert into copy_cancel.b values (7)"
            ),
        );
    }
    for (at, to) in places.iter().enumerate() {
        let from = places[(at + 1) % places.len()].connection.clone();
        let mut job = one(("copy_cancel", "a"), ("copy_cancel", "b"));
        job.if_there = IfThere::Replace;
        let connection = to.connection.clone();
        let mut running = Running::start(move |control| {
            job.plan(&from, &connection, control)?
                .run(&from, &connection, control)
        });
        while block_on(running.progress()).unwrap().rows == 0 {}
        running.cancel();
        let error = running.result_blocking().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled, "{error}");
        assert_eq!(texts(to, "select id from copy_cancel.b"), ["7"]);
        let tables = "select table_name from information_schema.tables \
                      where table_schema = 'copy_cancel' order by 1";
        assert_eq!(texts(to, tables), ["a", "b"]);
    }
    places
        .iter()
        .for_each(|place| place.drop_schema("copy_cancel"));
}

/// Where the rows come from, nothing has to be allowed.
#[test]
fn a_read_only_connection_is_enough_to_read_from() {
    let places = Place::all();
    let readers = Place::readers();
    for (at, reader) in readers.iter().enumerate() {
        let to = &places[(at + 1) % places.len()];
        places[at].schema("copy_reader");
        run(
            &places[at].session,
            "create table copy_reader.a (id int primary key, v varchar(9)); \
             insert into copy_reader.a values (1, 'x')",
        );
        to.schema("copy_read");
        let job = one(("copy_reader", "a"), ("copy_read", "a"));
        assert_eq!(copy(reader, to, &job).unwrap().rows, 1);
        let pair = TablePair::new(job.tables[0].to.clone(), job.tables[0].from.clone());
        let wanted = reader.connection.clone();
        let diff = to.work(move |to, control| Comparison::new(to, &wanted).compare(&pair, control));
        assert!(diff.unwrap().is_same());
        assert!(copy(to, reader, &one(("copy_read", "a"), ("copy_reader", "b"))).is_err());
        to.drop_schema("copy_read");
        places[at].drop_schema("copy_reader");
    }
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963);
        ((self.0 >> 33) as usize) % end
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

/// Types, and values that both kinds of servers can hold.
const RANDOM: &[(&str, &str, &[&str])] = &[
    (
        "bigint",
        "bigint",
        &["0", "-9223372036854775808", "9223372036854775807"],
    ),
    ("smallint", "smallint", &["-32768", "32767", "7"]),
    ("boolean", "tinyint(1)", &["true", "false"]),
    (
        "numeric(20,6)",
        "decimal(20,6)",
        &["0.000001", "-99999999999999.999999", "1.5"],
    ),
    ("real", "float", &["0.1", "-3.4e38", "1e-30", "16777216"]),
    (
        "double precision",
        "double",
        &["0.1", "1e300", "-2.2250738585072014e-308"],
    ),
    (
        "text",
        "longtext character set utf8mb4",
        &["''", "' a '", "'🦦é'", "'NULL'", "'a''b'"],
    ),
    (
        "varchar(20)",
        "varchar(20) character set utf8mb4",
        &["''", "'x '", "'ÄöÜ'", "'12345678901234567890'"],
    ),
    ("bytea", "longblob", &["''", "'abc'"]),
    (
        "date",
        "date",
        &["'1000-01-01'", "'9999-12-31'", "'2024-02-29'"],
    ),
    ("time(6)", "time(6)", &["'00:00:00'", "'23:59:59.999999'"]),
    (
        "timestamp(3)",
        "datetime(3)",
        &["'2020-01-01 00:00:00.001'", "'9999-12-31 23:59:59'"],
    ),
    (
        "jsonb",
        "json",
        &["'{}'", "'[1, null, \"é\"]'", "'{\"a\": {\"b\": 0.5}}'"],
    ),
];

/// Tables with any columns and keys in any order.
#[test]
fn random_tables_go_there_and_back() {
    let places = Place::all();
    for place in &places {
        place.schema("copy_random");
    }
    let rounds = std::env::var("OTTERBASE_ROUNDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(12);
    for round in 0..rounds {
        let mut dice = Dice(round);
        let from = &places[dice.below(places.len())];
        let to = &places[dice.below(places.len())];
        let what = format!("round {round}, {}", to.connection.server().version);
        let mut columns = Vec::new();
        let mut picks = Vec::new();
        for ix in 0..1 + dice.below(9) {
            let (postgres, mysql, values) = RANDOM[dice.below(RANDOM.len())];
            let name = dice.pick(&["Order", "a b", "ü", "x'y", "select", "a.b", "q\\r"]);
            let name = from
                .connection
                .dialect()
                .quote_identifier(&format!("{name}{ix}"));
            let type_name = if from.is_postgres() { postgres } else { mysql };
            columns.push(format!("{name} {type_name}"));
            picks.push(values);
        }
        let at = dice.below(columns.len() + 1);
        columns.insert(at, "id int not null".into());
        let numbers: Vec<_> = (0..dice.below(700)).collect();
        let rows = numbers.iter().map(|id| {
            let mut row: Vec<String> = picks
                .iter()
                .map(|values| {
                    if dice.below(5) == 0 {
                        "null".into()
                    } else {
                        dice.pick(values).into()
                    }
                })
                .collect();
            row.insert(at, format!("{}", id * 7 % 701));
            format!("({})", row.join(", "))
        });
        let rows = rows.collect::<Vec<_>>().join(", ");
        // Without a key, the rows are only counted.
        let key = if dice.below(4) == 0 {
            ""
        } else {
            ", primary key (id)"
        };
        for table in ["a", "back"] {
            let sql = format!(
                "drop table if exists copy_random.{table}; \
                 create table copy_random.{table} ({}{key})",
                columns.join(", ")
            );
            run(&from.session, &sql);
        }
        if !rows.is_empty() {
            run(
                &from.session,
                &format!("insert into copy_random.a values {rows}"),
            );
        }
        let mut there = one(("copy_random", "a"), ("copy_random", "there"));
        there.if_there = dice.pick(&[IfThere::Replace, IfThere::Fail]);
        run(&to.session, "drop table if exists copy_random.there");
        let mut back = one(("copy_random", "there"), ("copy_random", "back"));
        back.if_there = dice.pick(&[IfThere::Append, IfThere::Empty]);
        for (from, to, job) in [(from, to, there), (to, from, back)] {
            let done = copy(from, to, &job).unwrap_or_else(|error| panic!("{what}: {error}"));
            assert_eq!((done.rows, done.bad), (numbers.len() as u64, 0), "{what}");
        }
        assert_same(from, "copy_random.a", "copy_random.back", &what);
    }
    places
        .iter()
        .for_each(|place| place.drop_schema("copy_random"));
}
