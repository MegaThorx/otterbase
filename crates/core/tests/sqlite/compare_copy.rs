//! Copying tables from file to file, and between files and servers. What
//! arrives is checked by the databases themselves.

use otterbase_core::{
    Connection,
    catalog::ObjectName,
    compare::{Copied, CopyPlan, CopyTable, CopyTables, IfThere, OnMisfit},
    transfer::{JobError, Running},
};

use crate::{
    File, all, common,
    compare_rows::{compare, exact, pair},
    one,
    rebuild::Dice,
};
use common::{fetch, place::Place, run};

fn plan(from: &Connection, to: &Connection, job: &CopyTables) -> Result<CopyPlan, JobError> {
    let (from, to, job) = (from.clone(), to.clone(), job.clone());
    Running::start(move |control| job.plan(&from, &to, control)).result_blocking()
}

fn copy(from: &Connection, to: &Connection, job: &CopyTables) -> Result<Copied, JobError> {
    let (from, to, job) = (from.clone(), to.clone(), job.clone());
    Running::start(move |control| job.plan(&from, &to, control)?.run(&from, &to, control))
        .result_blocking()
}

type Name<'a> = (&'a str, &'a str);

fn tables(list: &[(Name, Name)]) -> CopyTables {
    let list = list.iter().map(|(from, to)| {
        CopyTable::new(ObjectName::new(from.0, from.1), ObjectName::new(to.0, to.1))
    });
    CopyTables::new(list.collect())
}

fn notes(plan: &CopyPlan) -> Vec<&str> {
    let notes = plan.tables.iter().flat_map(|table| &table.notes);
    notes.map(String::as_str).collect()
}

fn definitions(file: &File) -> Vec<String> {
    let sql = "select sql from sqlite_schema where sql is not null order by type desc, name";
    let other = file.other();
    let mut statement = other.prepare(sql).unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

fn text(place: &Place, sql: &str) -> Vec<String> {
    let rows = fetch(&place.session, sql).unwrap_or_else(|error| panic!("{error}\n{sql}"));
    let columns = rows.columns().len();
    let cells = rows.iter().flat_map(|row| {
        let cells = (0..columns).map(|ix| row.string(ix).unwrap_or("NULL".into()));
        cells.collect::<Vec<_>>()
    });
    cells.collect()
}

const SHOP: &str = "
    create table customers ( -- people
        id integer primary key autoincrement,
        mail text collate nocase not null unique on conflict ignore,
        note text default 'it''s new',
        made datetime not null default current_timestamp,
        shout text generated always as (upper(note)) stored,
        score decimal(5,2) default 1.5 check (score < 100)
    );
    create index \"by score\" on customers (score desc, lower(mail)) where score > 0;
    create table orders (id integer primary key, customer int not null references customers
        on delete cascade, parent integer references orders(id), sum int not null);
    create index sums on orders (sum desc, customer);
    create table settings (name any primary key, value any) strict, without rowid;
    insert into customers (id, mail) values (5, 'a@b'), (41, 'c@d');
    insert into orders values (1, 5, null, 10), (8, 41, null, 30), (7, 41, 8, 20);
    insert into settings values (1, '1'), ('1', 1), (x'31', 1.0);";

/// From one file to another, a table stays word for word what it was.
#[test]
fn a_table_is_the_same_in_another_file() {
    let from = File::new(SHOP);
    let to = File::new("");
    let names = ["orders", "settings", "customers"];
    let list = names.map(|name| (("main", name), ("main", name)));
    let mut job = tables(&list);
    let plan = plan(&from.connection, &to.connection, &job).unwrap();
    assert_eq!(notes(&plan), [""; 0]);
    for if_there in [
        IfThere::Fail,
        IfThere::Replace,
        IfThere::Empty,
        IfThere::Replace,
    ] {
        job.if_there = if_there;
        let done = copy(&from.connection, &to.connection, &job);
        let done = done.unwrap_or_else(|error| panic!("{if_there:?}: {error}"));
        assert_eq!((done.rows, done.bad), (8, 0));
        assert_eq!(definitions(&to), definitions(&from));
        for (name, columns) in [
            (
                "customers",
                &["id", "mail", "note", "made", "shout", "score"][..],
            ),
            ("orders", &["id", "customer", "parent", "sum"]),
            ("settings", &["name", "value"]),
        ] {
            assert_eq!(exact(&to, name, columns), exact(&from, name, columns));
        }
    }
    // The next number is a new one.
    let next = "insert into customers (mail) values ('x') returning id";
    assert_eq!(one(&to.session(), next), "42");
}

/// The file is locked while it changes, also for whoever reads the table that
/// is copied, once the changes don't fit into memory any longer.
#[test]
fn a_table_is_copied_within_its_file() {
    for journal in ["delete", "wal"] {
        let from = File::new(&format!(
            "pragma journal_mode = {journal};
             create table big (id integer primary key, v text not null, w blob);
             create index big_v on big (v);
             with recursive n(i) as (select 1 union all select i + 1 from n where i < 40000)
               insert into big select i, printf('%0200d', i), zeroblob(i % 300) from n"
        ));
        let again = common::open_url(&from.path, |_| {});
        for other in [&from.connection, &again.1] {
            let mut job = tables(&[(("main", "big"), ("main", "copy"))]);
            job.if_there = IfThere::Replace;
            let done = copy(&from.connection, other, &job).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((done.rows, done.notes), (40000, vec![]));
            let sql = "select count(*), (select count(*) from (select * from big except \
                       select * from copy)) from copy";
            assert_eq!(all(&from.session(), sql), [["40000", "0"]]);
            let index = "select sql from sqlite_schema where tbl_name = 'copy' and type = 'index'";
            let index = one(&from.session(), index);
            assert!(index.contains("copy") && index.contains("(v)"), "{index}");
        }
    }
}

/// A database in memory has no file to tell it by, and is locked as a whole.
#[test]
fn tables_in_memory_and_attached_files_are_copied() {
    let sql = "create table a (id integer primary key, v); insert into a values (1, '1'), (2, 1)";
    let count = "select count(*) from (select id, v, typeof(v) from a intersect \
                 select id, v, typeof(v) from b)";
    let (_core, memory) = common::open_url(":memory:", |_| {});
    let session = memory.open_session().recv_blocking().unwrap().unwrap();
    run(&session, sql);
    let within = tables(&[(("main", "a"), ("main", "b"))]);
    assert_eq!(copy(&memory, &memory, &within).unwrap().rows, 2);
    assert_eq!(all(&session, count), [["2"]]);
    // Two of them are not the same.
    let (_core, other) = common::open_url(":memory:", |_| {});
    let there = tables(&[(("main", "a"), ("main", "a"))]);
    assert_eq!(copy(&memory, &other, &there).unwrap().rows, 2);

    let second = File::new("");
    let first = File::with(sql, |profile| {
        let name = format!("{}x", otterbase_core::file_options::ATTACH);
        profile.params.options.insert(name, second.path.clone());
    });
    let there = tables(&[(("main", "a"), ("x", "b"))]);
    assert_eq!(
        copy(&first.connection, &first.connection, &there)
            .unwrap()
            .rows,
        2
    );
    let back = tables(&[(("x", "b"), ("main", "b"))]);
    assert_eq!(
        copy(&first.connection, &first.connection, &back)
            .unwrap()
            .rows,
        2
    );
    assert_eq!(all(&first.session(), count), [["2"]]);
    // Rows are read before a table is replaced or emptied, also through a view.
    run(
        &first.session(),
        "create view w as select * from b where id = 2",
    );
    let mut narrow = tables(&[(("main", "w"), ("main", "b"))]);
    for if_there in [IfThere::Empty, IfThere::Replace] {
        narrow.if_there = if_there;
        let done = copy(&first.connection, &first.connection, &narrow);
        let left = one(&first.session(), "select count(*) from b");
        match done {
            Ok(done) => assert_eq!((done.rows, &*left), (1, "1")),
            Err(error) => assert_eq!(left, "2", "{error}"),
        }
        run(&first.session(), "insert or ignore into b values (1, '1')");
    }
    for (from, to, connection) in [
        (("main", "A"), ("main", "a"), &first.connection),
        (("x", "b"), ("main", "b"), &second.connection),
    ] {
        let mut itself = tables(&[(from, to)]);
        for if_there in [IfThere::Replace, IfThere::Empty, IfThere::Append] {
            itself.if_there = if_there;
            let error = plan(&first.connection, connection, &itself).unwrap_err();
            assert!(error.message.contains("onto itself"), "{error}");
        }
    }
    // One connection holds a file that the other one opened itself.
    let again = tables(&[(("x", "b"), ("main", "c"))]);
    assert_eq!(
        copy(&first.connection, &second.connection, &again)
            .unwrap()
            .rows,
        2
    );
}

const POSTGRES: &str = "(id bigint primary key, flag boolean, small smallint, exact numeric,
    money numeric(12,3), single real, double double precision, note text, short varchar(7),
    fixed char(5), bytes bytea, day date, clock time(3), moment timestamp(4), stamp timestamptz,
    span interval, doc json, docb jsonb, uid uuid, bits bit(4), list int[], net inet, mood S.mood)";
const POSTGRES_ROWS: &str = "
    (1, true, 1, 1.5, 1.5, 0.1, 0.1, E'é🦦\\\\ \\t', 'ab', 'ab', '\\x00ff', '2020-02-29', '10:00:00.123',
     '2020-01-01 10:00:00.1234', '2020-06-01 10:00:00.123456+02', '1 day', '{\"b\": 1.50}',
     '{\"b\": 1.5}', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '0101', '{1,null}', '10.0.0.1/8', 'good'),
    (9223372036854775807, false, -32768, -123456789012345, -0.001, 3.4028235e38, 5e-324, '007', '1.0',
     '', '\\x', '0044-03-15 BC', '24:00', '9999-12-31 23:59:59.9999', '-infinity', '-1 mon', 'null',
     '[]', null, '0000', '{}', '::1', 'bad ''one'''),
    (-9223372036854775808, null, null, 1e20, null, 1e-38, 1.7976931348623157e308, E'\\n', '\\N', '1',
     '\\x5c27', 'infinity', null, null, null, null, '1e2', '1.0', null, '1111', null, null, null),
    (4, null, 0, 0, 0, 'Infinity', '-Infinity', '', '', null, null, null, null, null, null, null, null,
     null, null, null, null, null, null)";
const MYSQL: &str = "(id bigint unsigned primary key, flag tinyint(1), tiny tinyint unsigned,
    exact decimal(30,10), money decimal(12,3), single float, `double` double,
    note text character set utf8mb4, short varchar(7) character set utf8mb4, fixed char(5),
    bin binary(4), vary varbinary(9), bytes blob, day date, clock time(3), moment datetime(4),
    stamp timestamp(6) null, yr year, doc json, bits bit(10), kind enum('x', 'y''s'), some set('p', 'q'))";
const MYSQL_ROWS: &str = "
    (1, 1, 1, 1.5, 1.5, 0.1, 0.1, 'é🦦\\\\ \\t', 'ab', 'ab', 'ab', x'00ff', x'00ff5c27', '2020-02-29',
     '10:00:00.123', '2020-01-01 10:00:00.1234', '2020-06-01 10:00:00.123456', 2020, '{\"b\": 1.5}',
     b'101', 'x', 'p,q'),
    (9223372036854775807, -128, 255, -0.0000000001, -0.001, -3.40282346e38, 1.7976931348623157e308,
     'x\\0y', '007', '', '', '', '', '0000-00-00', '-838:59:59', '0000-00-00 00:00:00',
     '1970-01-01 00:00:01', 0, 'null', b'0', 'y''s', ''),
    (3, null, null, null, null, 1.1754944e-38, 2.2250738585072014e-308, '\\\\N', null, null, null, null,
     null, '2020-02-31', null, null, null, 1901, '12', b'1111111111', null, null)";

fn wide(place: &Place, schema: &str) -> (String, &'static str) {
    match place.is_postgres() {
        true => (POSTGRES.replace("S.", &format!("{schema}.")), POSTGRES_ROWS),
        false => (MYSQL.to_owned(), MYSQL_ROWS),
    }
}

/// Whether the server finds the same rows in both tables. SQLite has no `-0`,
/// and writes `1` for `1.0` in a number without a size.
fn assert_same(place: &Place, a: &str, b: &str) {
    if place.is_postgres() {
        let sql = format!(
            "select string_agg(case when format_type(atttypid, atttypmod) = 'numeric' \
             then format('trim_scale(%I)::text', attname) \
             when atttypid = 'json'::regtype then format('%I::jsonb', attname) \
             else format('%I::text', attname) end, ', ' order by attnum) \
             from pg_attribute where attrelid = '{a}'::regclass and attnum > 0"
        );
        let columns = &text(place, &sql)[0];
        for (a, b) in [(a, b), (b, a)] {
            let sql = format!("select {columns} from {a} except all select {columns} from {b}");
            assert_eq!(text(place, &sql), [""; 0], "only in {a}");
        }
    } else {
        let sum = |table: &str| text(place, &format!("checksum table {table} extended"))[1].clone();
        assert_eq!(sum(a), sum(b), "{a} and {b}");
    }
}

/// Every type of a server into a file and back into the types it had.
#[test]
fn servers_keep_their_rows_in_files() {
    for place in Place::all() {
        let schema = "copy_file";
        place.schema(schema);
        if place.is_postgres() {
            let sql = format!("create type {schema}.mood as enum ('good', 'bad ''one''')");
            run(&place.session, &sql);
        } else {
            run(
                &place.session,
                "set sql_mode = 'STRICT_ALL_TABLES,ALLOW_INVALID_DATES', time_zone = '+00:00'",
            );
        }
        let (types, rows) = wide(&place, schema);
        for name in ["a", "back"] {
            run(
                &place.session,
                &format!("create table {schema}.{name} {types}"),
            );
        }
        run(
            &place.session,
            &format!("insert into {schema}.a values {rows}"),
        );
        let file = File::new("");
        let there = tables(&[((schema, "a"), ("main", "a \"b\" `c`"))]);
        let planned = plan(&place.connection, &file.connection, &there).unwrap();
        let done = copy(&place.connection, &file.connection, &there);
        let done = done.unwrap_or_else(|error| panic!("{error}\n{:#?}", notes(&planned)));
        let count = rows.matches("),\n").count() as u64 + 1;
        assert_eq!((done.rows, done.bad, done.notes), (count, 0, vec![]));
        let kinds = "select typeof(id), typeof(exact), exact, typeof(money), typeof(\"double\"), \
                     typeof(note), typeof(bytes), hex(bytes), stamp, typeof(bits) \
                     from \"a \"\"b\"\" `c`\" where id = 1";
        let (bytes, stamp) = match place.is_postgres() {
            true => ("00FF", "2020-06-01 08:00:00.123456+00:00"),
            false => ("00FF5C27", "2020-06-01 10:00:00.123456+00:00"),
        };
        let found = &all(&file.session(), kinds)[0];
        assert_eq!(
            found[..],
            [
                "integer", "real", "1.5", "real", "real", "text", "blob", bytes, stamp, "text"
            ]
        );
        let is_date = "select count(*) from \"a \"\"b\"\" `c`\" \
                       where unixepoch(stamp) is not null and id = 1";
        assert_eq!(one(&file.session(), is_date), "1");
        let mut back = tables(&[(("main", "a \"b\" `c`"), (schema, "back"))]);
        back.if_there = IfThere::Append;
        let done = copy(&file.connection, &place.connection, &back);
        assert_eq!(done.unwrap_or_else(|error| panic!("{error}")).rows, count);
        if place.connection.server().version.contains("MariaDB") {
            let sql = format!(
                "update {schema}.a set doc = json_normalize(doc); \
                 update {schema}.back set doc = json_normalize(doc)"
            );
            run(&place.session, &sql);
        }
        assert_same(&place, &format!("{schema}.a"), &format!("{schema}.back"));
        run(
            &place.session,
            &match place.is_postgres() {
                true => format!(
                    "create table {schema}.said (a int); \
                     comment on column {schema}.said.a is 'Hello'"
                ),
                false => format!("create table {schema}.said (a int comment 'Hello')"),
            },
        );
        let mut said = tables(&[((schema, "said"), ("main", "said"))]);
        let planned = |job: &CopyTables| plan(&place.connection, &file.connection, job).unwrap();
        let says =
            |plan: &CopyPlan| format!("{:?}", notes(plan)).contains("Comments aren't copied");
        assert!(says(&planned(&said)));
        said.comments = false;
        assert!(!says(&planned(&said)));
        place.drop_schema(schema);
    }
}

const FILE: &str = "(id integer primary key, whole bigint, tiny tinyint(1), flag boolean, \
    exact decimal(12,4), any_number numeric, float real, note text, short varchar(7), \
    bytes blob, day date, clock time, moment datetime, doc json, uid uuid, free)";
const FILE_ROWS: &str = "
    (1, 9007199254740993, 1, 1, 1.5, 0.1, 0.1, 'é🦦\\ \t', '007', x'00ff5c27', '2020-02-29',
     '10:00:00.123', '2020-01-01 10:00:00.1234', '{\"a\": 1.5}', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'text'),
    (-9223372036854775808, 9223372036854775807, -128, 0, -99999999.9999, 123456789012, 1e300, '', '', x'',
     '1000-01-01', '00:00:00', '9999-12-31 23:59:59', '[]', null, '007'),
    (9223372036854775807, null, null, null, null, null, null, null, null, null, null, null, null, null,
     null, null)";

/// What files hold goes into new tables of servers and back, with its kinds.
#[test]
fn files_keep_their_rows_in_servers() {
    for place in Place::all() {
        let schema = "copy_file_out";
        place.schema(schema);
        let file = File::new(&format!(
            "create table a {FILE}; create table back {FILE}; insert into a values {FILE_ROWS}"
        ));
        let there = tables(&[(("main", "a"), (schema, "a"))]);
        let planned = plan(&file.connection, &place.connection, &there).unwrap();
        let said = notes(&planned);
        let free = said
            .iter()
            .any(|note| note.starts_with("free can hold anything"));
        assert!(free, "{said:?}");
        assert_eq!(
            said.len(),
            if place.is_postgres() { 1 } else { 3 },
            "{said:?}"
        );
        let done = copy(&file.connection, &place.connection, &there);
        let done = done.unwrap_or_else(|error| panic!("{error}\n{:#?}", notes(&planned)));
        assert_eq!((done.rows, done.notes), (3, vec![]));
        let mut back = tables(&[((schema, "a"), ("main", "back"))]);
        back.if_there = IfThere::Append;
        copy(&place.connection, &file.connection, &back).unwrap_or_else(|e| panic!("{e}"));
        let columns = [
            "id",
            "whole",
            "tiny",
            "flag",
            "exact",
            "any_number",
            "float",
            "note",
            "short",
            "bytes",
            "day",
            "clock",
            "uid",
            "free",
        ];
        assert_eq!(exact(&file, "back", &columns), exact(&file, "a", &columns));
        // Without a time zone or another spelling, moments are the same.
        let diff = compare(&file.connection, &file.connection, pair("back", "a")).unwrap();
        let same = compare(&place.connection, &file.connection, {
            let mut pair = pair("a", "a");
            pair.now.schema = schema.into();
            pair
        });
        assert!(same.unwrap().is_same());
        let changed: Vec<_> = diff.rows.read(None, 0, 9).unwrap();
        for (_, row) in &changed {
            for (column, is_changed) in diff.pair.columns.iter().zip(&row.changed) {
                assert!(!is_changed || column.now == "moment" || column.now == "doc");
            }
        }

        // Each row that doesn't fit is named, and nothing is copied.
        run(
            &file.session(),
            "create table odd (id integer primary key, n int, t text, s varchar(3));
             insert into odd values (1, 'abc', 'x', 'x'), (2, 1.5, 'x', 'x'), (3, 1, x'00', 'x'),
               (4, 1, cast(x'ff' as text), 'x'), (5, 1, 'x', 'long'), (6, 1, 'fine', 'x')",
        );
        let mut odd = tables(&[(("main", "odd"), (schema, "odd"))]);
        let error = copy(&file.connection, &place.connection, &odd).unwrap_err();
        for part in [
            "5 rows don't fit, so nothing was copied",
            "id = 1: n isn't a whole number",
            "id = 2: n isn't a whole number",
            "id = 3: t is a blob",
            "id = 4: t isn't valid text",
            "id = 5: s is longer than 3 characters",
        ] {
            assert!(error.message.contains(part), "{error}");
        }
        let exists = format!(
            "select count(*) from information_schema.tables where table_schema = '{schema}'"
        );
        assert_eq!(text(&place, &exists), ["1"]);
        odd.on_misfit = OnMisfit::LeaveOut;
        let done = copy(&file.connection, &place.connection, &odd).unwrap();
        assert_eq!((done.rows, done.bad), (1, 5));
        place.drop_schema(schema);
    }
}

/// Keys, defaults, counters and references work on the other side.
#[test]
fn tables_work_as_before() {
    for place in Place::all() {
        let schema = "copy_file_shop";
        place.schema(schema);
        let file = File::new(SHOP);
        // The wrong way round on purpose.
        let mut job = tables(&[
            (("main", "orders"), (schema, "orders")),
            (("main", "customers"), (schema, "customers")),
        ]);
        for if_there in [IfThere::Fail, IfThere::Replace, IfThere::Empty] {
            job.if_there = if_there;
            let done = copy(&file.connection, &place.connection, &job);
            let done = done.unwrap_or_else(|error| panic!("{if_there:?}: {error}"));
            assert_eq!((done.rows, done.bad), (5, 0));
            assert!(!done.notes.iter().any(|note| note.contains("couldn't")));
        }
        job.if_there = IfThere::Replace;
        let planned = plan(&file.connection, &place.connection, &job).unwrap();
        let said = notes(&planned).join("\n");
        for part in [
            "mail is no longer compared by nocase",
            "shout is computed",
            "The rule check",
            "The index by score",
        ] {
            assert!(said.contains(part), "{said}");
        }
        let new = format!("insert into {schema}.customers (mail) values ('new')");
        run(&place.session, &new);
        let sql = format!("select id, note, score from {schema}.customers where mail = 'new'");
        assert_eq!(text(&place, &sql), ["42", "it's new", "1.50"]);
        assert!(fetch(&place.session, &new).is_err(), "the mail is unique");
        run(
            &place.session,
            &format!("insert into {schema}.orders (customer, sum) values (41, 1)"),
        );
        for wrong in [
            "(customer, sum) values (99, 1)",
            "(customer, parent, sum) values (5, 99, 1)",
        ] {
            let sql = format!("insert into {schema}.orders {wrong}");
            assert!(fetch(&place.session, &sql).is_err(), "{wrong}");
        }
        run(
            &place.session,
            &format!("delete from {schema}.customers where id = 41"),
        );
        assert_eq!(
            text(&place, &format!("select id from {schema}.orders")),
            ["1"]
        );

        // And from there into a new file.
        let back = File::new("");
        let mut job = tables(&[
            ((schema, "orders"), ("main", "Orders")),
            ((schema, "customers"), ("main", "customers")),
        ]);
        for if_there in [IfThere::Fail, IfThere::Replace, IfThere::Empty] {
            job.if_there = if_there;
            let done = copy(&place.connection, &back.connection, &job);
            let done = done.unwrap_or_else(|error| panic!("{if_there:?}: {error}"));
            assert_eq!((done.rows, done.bad), (3, 0));
        }
        let session = back.session();
        let new = "insert into customers (mail) values ('newer') returning id, note, score";
        assert_eq!(all(&session, new), [["43", "it's new", "1.5"]]);
        assert!(fetch(&session, new).is_err(), "the mail is unique");
        let made = "select unixepoch(made) > 1700000000 from customers where id = 43";
        assert_eq!(one(&session, made), "1");
        run(&session, "insert into orders (customer, sum) values (5, 1)");
        for wrong in [
            "(customer, sum) values (99, 1)",
            "(customer, parent, sum) values (5, 99, 1)",
        ] {
            assert!(fetch(&session, &format!("insert into orders {wrong}")).is_err());
        }
        run(&session, "delete from customers where id = 5");
        assert_eq!(one(&session, "select count(*) from orders"), "0");
        let index = "select sql from sqlite_schema where type = 'index' and sql is not null";
        let indexes = all(&session, index).concat().join("\n");
        assert!(indexes.contains(r#"("sum" DESC, "customer")"#), "{indexes}");
        place.drop_schema(schema);
    }
}

/// Whatever goes wrong, the file is as it was.
#[test]
fn a_failed_copy_changes_nothing() {
    let from = File::new(
        "pragma foreign_keys = off;
         create table a (id integer primary key, v text); insert into a values (1, 'x'), (2, 'y');
         create table b (id integer primary key, a references a); insert into b values (1, 1), (2, 7);
         create table n (k integer primary key, v numeric); insert into n values (1, 5);
         create view see as select * from a",
    );
    let to = File::new(
        "create table A (id integer primary key, v text); insert into A values (1, 'mine');
         create table other (id integer primary key, a references A);
         create table t (k integer primary key, v text)",
    );
    let was = (definitions(&to), exact(&to, "a", &["id", "v"]));
    let is_as_it_was = |what: &str| {
        let now = (definitions(&to), exact(&to, "a", &["id", "v"]));
        assert_eq!(now, was, "{what}");
    };
    let try_it = |job: &CopyTables| {
        let error = copy(&from.connection, &to.connection, job).unwrap_err();
        is_as_it_was(&error.message);
        error.message
    };
    let mut job = tables(&[(("main", "a"), ("main", "A"))]);
    assert!(try_it(&job).contains("is there already"));
    job.if_there = IfThere::Replace;
    assert!(try_it(&job).contains("main.other refers to it"));
    job.if_there = IfThere::Append;
    let error = try_it(&job);
    assert!(error.contains("id = 1: UNIQUE"), "{error}");
    // Rows that refer to nothing are common in files.
    let both = tables(&[
        (("main", "b"), ("main", "b2")),
        (("main", "a"), ("main", "a2")),
    ]);
    let error = try_it(&both);
    assert!(
        error.contains("1 row of main.b2 would refer to rows of main.a2"),
        "{error}"
    );
    let mut without = both.clone();
    without.foreign_keys = false;
    assert_eq!(
        copy(&from.connection, &to.connection, &without)
            .unwrap()
            .rows,
        4
    );
    run(&to.session(), "drop table a2; drop table b2");
    is_as_it_was("after that");
    // Somebody else is writing.
    let other = to.other();
    other.execute_batch("begin immediate").unwrap();
    let c = tables(&[(("main", "a"), ("main", "c"))]);
    let error = copy(&from.connection, &to.connection, &c).unwrap_err();
    assert!(error.message.contains("locked"), "{error}");
    other.execute_batch("rollback").unwrap();
    is_as_it_was("locked");
    // A view becomes a table.
    let view = tables(&[(("main", "see"), ("main", "seen"))]);
    let planned = plan(&from.connection, &to.connection, &view).unwrap();
    assert!(notes(&planned)[0].contains("rows that the view has now"));
    assert_eq!(
        copy(&from.connection, &to.connection, &view).unwrap().rows,
        2
    );
    // Numbers that a column would change.
    run(
        &from.session(),
        "create table w (k integer primary key, v); insert into w values (1, '007')",
    );
    let mut numbers = tables(&[(("main", "w"), ("main", "w"))]);
    numbers.tables[0].types = vec![("v".into(), "numeric".into())];
    let error = copy(&from.connection, &to.connection, &numbers).unwrap_err();
    assert!(error.message.contains("another number"), "{error}");
}

/// Numbers that only MySQL has are refused by a number, and kept by text.
#[test]
fn numbers_that_are_too_large_are_said() {
    for place in Place::all()
        .into_iter()
        .filter(|place| !place.is_postgres())
    {
        let schema = "copy_file_large";
        place.schema(schema);
        run(
            &place.session,
            &format!(
                "create table {schema}.a (id bigint unsigned primary key, v int); \
                 insert into {schema}.a values (9, 1), (10, 2), (9223372036854775807, 3), \
                 (9223372036854775808, 4), (18446744073709551615, 5)"
            ),
        );
        let file = File::new("");
        let mut job = tables(&[((schema, "a"), ("main", "a"))]);
        let planned = plan(&place.connection, &file.connection, &job).unwrap();
        assert!(notes(&planned)[0].contains("id"), "{:?}", notes(&planned));
        let error = copy(&place.connection, &file.connection, &job).unwrap_err();
        assert!(error.message.contains("2 rows don't fit"), "{error}");
        assert!(
            error.message.contains("id = 18446744073709551615: id "),
            "{error}"
        );
        assert_eq!(definitions(&file), [""; 0]);
        job.tables[0].types = vec![("id".into(), "text".into())];
        let done = copy(&place.connection, &file.connection, &job).unwrap();
        assert_eq!(done.rows, 5);
        let sql = "select typeof(id), id from a where v = 5";
        assert_eq!(
            all(&file.session(), sql),
            [["text", "18446744073709551615"]]
        );
        place.drop_schema(schema);
    }
}

/// For PostgreSQL, MySQL, and SQLite, with values that all of them hold.
const RANDOM: &[(&str, &str, &str, &[&str])] = &[
    (
        "bigint",
        "bigint",
        "bigint",
        &["0", "-9223372036854775808", "9223372036854775807"],
    ),
    (
        "smallint",
        "smallint",
        "smallint",
        &["-32768", "32767", "7"],
    ),
    ("boolean", "tinyint(1)", "boolean", &["true", "false"]),
    (
        "numeric(15,6)",
        "decimal(15,6)",
        "decimal(15,6)",
        &["0.000001", "-999999999.999999", "1.5"],
    ),
    (
        "real",
        "float",
        "real",
        &["0.1", "-3.4e38", "1e-30", "16777216"],
    ),
    (
        "double precision",
        "double",
        "double",
        &["0.1", "1e300", "-2.2250738585072014e-308"],
    ),
    (
        "text",
        "longtext character set utf8mb4",
        "text",
        &["''", "' a '", "'🦦é'", "'NULL'", "'a''b'", "'007'"],
    ),
    (
        "varchar(20)",
        "varchar(20) character set utf8mb4",
        "varchar(20)",
        &["''", "'x '", "'ÄöÜ'", "'1e3'"],
    ),
    ("bytea", "longblob", "blob", &["''", "'abc'"]),
    (
        "date",
        "date",
        "date",
        &["'1000-01-01'", "'9999-12-31'", "'2024-02-29'"],
    ),
    (
        "time(6)",
        "time(6)",
        "time",
        &["'00:00:00'", "'23:59:59.999999'"],
    ),
    (
        "timestamp(3)",
        "datetime(3)",
        "datetime",
        &["'2020-01-01 00:00:00.001'", "'9999-12-31 23:59:59'"],
    ),
    (
        "jsonb",
        "json",
        "text",
        &["'{}'", "'[1, null, \"é\"]'", "'{\"a\": {\"b\": 0.5}}'"],
    ),
];

/// Tables with any columns, from any database through a file and back, and
/// from a file through any database and back.
#[test]
fn random_tables_go_there_and_back() {
    let schema = "copy_file_random";
    let places = Place::all();
    places.iter().for_each(|place| place.schema(schema));
    let seeds = std::env::var("OTTERBASE_TEST_SEEDS").unwrap_or("0..24".into());
    let (from, to) = seeds.split_once("..").unwrap();
    let mut copied = 0;
    for seed in from.parse::<u64>().unwrap()..to.parse().unwrap() {
        let mut dice = Dice(seed);
        // The table starts here, and goes to a file or a place.
        let file = File::new("");
        let mid = File::new("");
        let place = dice.below(places.len() + 1);
        let place = places.get(place);
        let starts_in_file = place.is_none() || dice.one_in(2);
        let (mut columns, mut picks) = (Vec::new(), Vec::new());
        for ix in 0..1 + dice.below(8) {
            let (postgres, mysql, sqlite, values) = *dice.pick(RANDOM);
            let name = dice.pick(&["Order", "a b", "ü", "x'y", "select", "a.b", "q\\r"]);
            let type_name = match place.filter(|_| !starts_in_file) {
                None => sqlite,
                Some(place) if place.is_postgres() => postgres,
                Some(_) => mysql,
            };
            let dialect = match place.filter(|_| !starts_in_file) {
                None => file.connection.dialect(),
                Some(place) => place.connection.dialect(),
            };
            let name = dialect.quote_identifier(&format!("{name}{ix}"));
            columns.push(format!("{name} {type_name}"));
            let as_blob = starts_in_file && sqlite == "blob";
            picks.push((values, as_blob));
        }
        let at = dice.below(columns.len() + 1);
        columns.insert(at, "id int not null".into());
        let key = if dice.one_in(4) {
            ""
        } else {
            ", primary key (id)"
        };
        let count = dice.below(700);
        let mut rows = Vec::new();
        for id in 0..count {
            let mut row: Vec<String> = Vec::new();
            for (values, as_blob) in &picks {
                let value = *dice.pick(values);
                row.push(match dice.one_in(5) {
                    true => "null".into(),
                    false if *as_blob => format!("cast({value} as blob)"),
                    false => value.to_owned(),
                });
            }
            row.insert(at, (id * 7 % 701).to_string());
            rows.push(format!("({})", row.join(", ")));
        }
        let make = |schema: &str| {
            let prefix = if schema.is_empty() {
                String::new()
            } else {
                format!("{schema}.")
            };
            let mut sql = String::new();
            for name in ["a", "back"] {
                sql += &format!(
                    "drop table if exists {prefix}{name}; \
                     create table {prefix}{name} ({}{key});",
                    columns.join(", ")
                );
            }
            if count > 0 {
                sql += &format!("insert into {prefix}a values {}", rows.join(", "));
            }
            sql
        };
        let (start, there, names) = match place {
            Some(place) if starts_in_file => {
                (&file.connection, &place.connection, ["main", schema])
            }
            Some(place) => (&place.connection, &mid.connection, [schema, "main"]),
            None => (&file.connection, &mid.connection, ["main", "main"]),
        };
        match place.filter(|_| !starts_in_file) {
            Some(place) => run(&place.session, &make(schema)),
            None => file.other().execute_batch(&make("")).unwrap(),
        }
        if let Some(place) = place {
            run(
                &place.session,
                &format!("drop table if exists {schema}.there"),
            );
        }
        let mut go = tables(&[((names[0], "a"), (names[1], "there"))]);
        go.if_there = *dice.pick(&[IfThere::Replace, IfThere::Fail]);
        let mut back = tables(&[((names[1], "there"), (names[0], "back"))]);
        back.if_there = *dice.pick(&[IfThere::Append, IfThere::Empty]);
        for (from, to, job) in [(start, there, go), (there, start, back)] {
            let done = copy(from, to, &job).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            assert_eq!((done.rows, done.bad), (count as u64, 0), "seed {seed}");
        }
        match place.filter(|_| !starts_in_file) {
            Some(place) => assert_same(place, &format!("{schema}.a"), &format!("{schema}.back")),
            None => {
                let diff = "select count(*) from (select * from a except select * from back)";
                assert_eq!(one(&file.session(), diff), "0", "seed {seed}");
            }
        }
        copied += 1;
    }
    println!("{copied} copied, ");
    places.iter().for_each(|place| place.drop_schema(schema));
}
