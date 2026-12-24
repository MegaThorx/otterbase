//! Comparing the rows of files and making them the same. SQLite itself says
//! what came out: with `typeof`, and every byte.

use otterbase_core::{
    Connection,
    catalog::ObjectName,
    compare::{
        Comparison, RowChoice, RowState, Sync, SyncOptions, Synced, TableDiff, TablePair, TableSync,
    },
    transfer::{IfExists, JobError, Running},
};

use crate::{File, all, common, rebuild::Dice};
use common::{fetch, place::Place, run};

const EVERYTHING: RowChoice = RowChoice {
    insert: true,
    update: true,
    delete: true,
    except: std::collections::BTreeSet::new(),
};

pub fn pair(now: &str, wanted: &str) -> TablePair {
    TablePair::new(
        ObjectName::new("main", now),
        ObjectName::new("main", wanted),
    )
}

pub fn compare(
    now: &Connection,
    wanted: &Connection,
    pair: TablePair,
) -> Result<TableDiff, JobError> {
    let (now, wanted) = (now.clone(), wanted.clone());
    Running::start(move |control| Comparison::new(&now, &wanted).compare(&pair, control))
        .result_blocking()
}

pub fn sync(
    connection: &Connection,
    diffs: Vec<TableDiff>,
    options: SyncOptions,
) -> Result<Synced, JobError> {
    let tables = diffs.into_iter().map(|diff| TableSync {
        diff,
        choice: EVERYTHING,
    });
    let sync = Sync {
        tables: tables.collect(),
        options,
    };
    let connection = connection.clone();
    Running::start(move |control| sync.run(&connection, control)).result_blocking()
}

fn script(connection: &Connection, diff: TableDiff) -> String {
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
    let (connection, file) = (connection.clone(), path.clone());
    Running::start(move |control| sync.export(&connection, &file, IfExists::Fail, control))
        .result_blocking()
        .unwrap();
    std::fs::read_to_string(&path).unwrap()
}

pub fn counts(diff: &TableDiff) -> [u64; 3] {
    RowState::ALL.map(|state| diff.rows.count(Some(state)))
}

/// Every value with its kind and all its bytes.
pub fn exact(file: &File, table: &str, columns: &[&str]) -> Vec<String> {
    let columns = columns.iter().map(|name| {
        format!(
            "typeof({name}) || ':' || case typeof({name}) when 'real' \
             then printf('%!.26g', {name}) else hex({name}) end"
        )
    });
    let sql = format!(
        "select {} from {table} order by 1",
        columns.collect::<Vec<_>>().join(" || ' ' || ")
    );
    let other = file.other();
    let mut statement = other.prepare(&sql).unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// Values that read alike, sort in odd ways, or get lost easily.
const VALUES: &[&str] = &[
    "0",
    "1",
    "-1",
    "1.0",
    "1.5",
    "-0.0",
    "9007199254740993",
    "9007199254740992.0",
    "9223372036854775807",
    "-9223372036854775808",
    "9e999",
    "-9e999",
    "1e300",
    "5e-324",
    "0.30000000000000004",
    "'1'",
    "'1.0'",
    "'1.5'",
    "'007'",
    "' 1'",
    "'1e3'",
    "'a'",
    "'A'",
    "'a '",
    "''",
    "x''",
    "x'31'",
    "x'00FF'",
    "'0x31'",
    "cast(x'61ff' as text)",
    "'0x61FF'",
    "'a' || char(0) || 'b'",
    "'1' || char(0)",
    "'2020-01-01'",
    "'é'",
    "'Inf'",
    "'12345678901234567890'",
    "'0.12345678901234567890'",
];

const TYPES: &[&str] = &[
    "text",
    "integer",
    "numeric",
    "real",
    "",
    "blob",
    "any",
    "text collate nocase",
    "varchar(3) collate rtrim",
];

fn table(dice: &mut Dice, name: &str, types: &[&str], values: &[&str]) -> String {
    let ending = if dice.one_in(3) { " without rowid" } else { "" };
    let mut sql = format!(
        "create table {name} (k {} not null primary key, v {}, w {}){ending};",
        // Another name for the rowid takes nothing but numbers.
        types[0].replace("integer", "int"),
        types[1],
        types[2]
    );
    for key in values {
        if dice.one_in(3) {
            continue;
        }
        let mut value = || match dice.one_in(6) {
            true => "null",
            false => VALUES[dice.below(VALUES.len())],
        };
        let (v, w) = (value(), value());
        // Some of them are the same for this column.
        sql += &format!("insert or ignore into {name} values ({key}, {v}, {w});\n");
    }
    sql
}

/// Tables with the same types become the same, down to every byte. With other
/// types, nothing is different afterwards, or nothing has changed.
#[test]
fn random_tables_become_the_same() {
    let seeds = std::env::var("OTTERBASE_TEST_SEEDS").unwrap_or("0..60".into());
    let (from, to) = seeds.split_once("..").unwrap();
    let (mut refused, mut changed) = (0, 0);
    for seed in from.parse::<u64>().unwrap()..to.parse().unwrap() {
        let mut dice = Dice(seed);
        let mut types = |_| TYPES[dice.below(TYPES.len())];
        let a: Vec<_> = (0..3).map(&mut types).collect();
        let b: Vec<_> = (0..3).map(&mut types).collect();
        let is_alike = dice.one_in(2);
        let b = if is_alike { a.clone() } else { b };
        let now = File::new(&table(&mut dice, "t", &a, VALUES));
        let wanted = File::new(&table(&mut dice, "t", &b, VALUES));
        let (now_exact, wanted_exact) = (
            || exact(&now, "t", &["k", "v", "w"]),
            exact(&wanted, "t", &["k", "v", "w"]),
        );
        let say = |what: &str| format!("seed {seed}, {a:?} like {b:?}: {what}");
        let was = now_exact();
        let find = || compare(&now.connection, &wanted.connection, pair("t", "t"));
        let diff = match find() {
            Ok(diff) => diff,
            // Text and numbers have no order in common.
            Err(error) => {
                assert!(!is_alike, "{}", say(&error.message));
                continue;
            }
        };
        if is_alike {
            let own: std::collections::HashSet<_> = was.iter().collect();
            let same = wanted_exact.iter().filter(|row| own.contains(row)).count();
            assert_eq!(diff.same, same as u64, "{}", say("counted"));
        }
        let result = match dice.one_in(3) {
            true if is_alike => {
                let script = script(&now.connection, diff);
                run(&now.session(), &script);
                Ok(())
            }
            _ => sync(&now.connection, vec![diff], SyncOptions::default()).map(|_| ()),
        };
        match result {
            Ok(()) => {
                changed += 1;
                let left = find().unwrap_or_else(|error| panic!("{}", say(&error.message)));
                assert!(left.is_same(), "{}", say("something is left"));
                if is_alike {
                    assert_eq!(now_exact(), wanted_exact, "{}", say("not the same"));
                }
            }
            Err(error) => {
                assert!(!is_alike, "{}", say(&error.message));
                // `a` and `A` can be the same for the key of one side.
                assert!(
                    error.message.contains("can't be written") || error.message.contains("UNIQUE"),
                    "{}",
                    say(&error.message)
                );
                assert_eq!(now_exact(), was, "{}", say("changed all the same"));
                refused += 1;
            }
        }
    }
    println!("{changed} changed, {refused} refused");
    assert!(changed > refused);
}

#[test]
fn strict_tables_and_keys_of_two_columns() {
    let sql = |rows: &str| {
        format!(
            "create table t (a any not null, b text not null, c integer, d real, e blob, f any,
               g int generated always as (c * 2) stored, primary key (b, a)) strict, without rowid;
             insert into t (a, b, c, d, e, f) values {rows}"
        )
    };
    let now = File::new(&sql(
        "(1, 'x', 5, 1.5, x'00', '1'), ('1', 'x', 5, 1.5, x'00', 1)",
    ));
    let wanted = File::new(&sql(
        "(1, 'x', 5, 1.5, x'00', 1), ('1', 'x', 5, 1.5, x'00', '1'), (x'31', 'x', null, null, null, 1.0)",
    ));
    let diff = compare(&now.connection, &wanted.connection, pair("t", "t")).unwrap();
    assert_eq!(counts(&diff), [1, 2, 0]);
    let (_, row) = &diff.rows.read(None, 0, 1).unwrap()[0];
    let at = diff.pair.columns.iter().position(|c| c.now == "f").unwrap();
    assert_eq!(row.kinds(at), Some([Some("text"), Some("integer")]));
    sync(&now.connection, vec![diff], SyncOptions::default()).unwrap();
    let columns = ["a", "b", "c", "d", "e", "f", "g"];
    assert_eq!(exact(&now, "t", &columns), exact(&wanted, "t", &columns));

    // An ordinary table makes a number of it, whatever the type is called.
    let any =
        File::new("create table t (k integer primary key, v any); insert into t values (1, 7)");
    let other = File::new(
        "create table t (k integer primary key, v any) strict; insert into t values (1, '7')",
    );
    let diff = compare(&any.connection, &other.connection, pair("t", "t")).unwrap();
    assert!(diff.is_same());
    let diff = compare(&other.connection, &any.connection, pair("t", "t")).unwrap();
    assert_eq!(counts(&diff), [0, 1, 0]);
}

/// Rows in the way of others are never replaced, whatever the table says.
#[test]
fn nothing_is_replaced_without_a_word() {
    let sql = "create table t (k integer primary key on conflict replace, \
               u text unique on conflict replace, v text not null on conflict replace default 'z');";
    let now = File::new(&format!(
        "{sql} insert into t values (1, 'a', 'x'), (2, 'b', 'y')"
    ));
    let wanted = File::new(&format!("{sql} insert into t values (3, 'a', 'x')"));
    let diff = compare(&now.connection, &wanted.connection, pair("t", "t")).unwrap();
    let was = exact(&now, "t", &["k", "u", "v"]);
    let only_insert = Sync {
        tables: vec![TableSync {
            diff,
            choice: RowChoice::default(),
        }],
        options: SyncOptions::default(),
    };
    let connection = now.connection.clone();
    let error = Running::start(move |control| only_insert.run(&connection, control))
        .result_blocking()
        .unwrap_err();
    assert!(error.message.contains("UNIQUE"), "{error}");
    assert_eq!(exact(&now, "t", &["k", "u", "v"]), was);
}

#[test]
fn rows_that_refer_to_others_are_looked_after() {
    let sql = |rows: &str| {
        format!(
            "create table parent (id integer primary key, name text unique);
             create table child (id integer primary key, parent references parent on delete cascade);
             create table strictly (id integer primary key, parent references parent(id));
             {rows}"
        )
    };
    let now = File::new(&sql(
        "insert into parent values (1, 'a'), (2, 'b'); insert into child values (1, 1), (2, 2)",
    ));
    let wanted = File::new(&sql(
        "insert into parent values (2, 'b'), (3, 'c'); insert into child values (2, 3)",
    ));
    let find = |name: &str| compare(&now.connection, &wanted.connection, pair(name, name)).unwrap();
    // Deleting the parent would take the child along.
    let error = sync(
        &now.connection,
        vec![find("parent")],
        SyncOptions::default(),
    )
    .unwrap_err();
    assert!(
        error.message.contains("main.child would be deleted"),
        "{error}"
    );
    assert_eq!(exact(&now, "child", &["id"]).len(), 2);
    let both = vec![find("parent"), find("child")];
    let done = sync(&now.connection, both, SyncOptions::default()).unwrap();
    assert_eq!((done.inserted, done.updated, done.deleted), (1, 1, 2));
    for (name, column) in [("parent", "name"), ("child", "parent")] {
        assert_eq!(
            exact(&now, name, &["id", column]),
            exact(&wanted, name, &["id", column])
        );
    }
    // The database refuses this, so nothing happens.
    run(&now.session(), "insert into strictly values (1, 3)");
    run(
        &wanted.session(),
        "delete from child; delete from parent where id = 3",
    );
    let both = vec![find("parent"), find("child")];
    let error = sync(&now.connection, both, SyncOptions::default()).unwrap_err();
    assert!(error.message.contains("FOREIGN KEY"), "{error}");
    assert_eq!(exact(&now, "child", &["id"]).len(), 1);
}

/// Most primary keys can be NULL, even more than once.
#[test]
fn primary_keys_without_a_value() {
    let sql = |rows: &str| {
        format!(
            "create table t (a text, b int, c, primary key (a, b)); insert into t values {rows}"
        )
    };
    let now = File::new(&sql(
        "('x', null, 1), (null, null, 2), ('y', 1, 3), ('z', null, 4)",
    ));
    let wanted = File::new(&sql(
        "('x', null, 5), (null, null, 2), (null, 1, 6), ('y', 1, 3)",
    ));
    let find = || compare(&now.connection, &wanted.connection, pair("t", "t"));
    let diff = find().unwrap();
    assert_eq!((counts(&diff), diff.same), ([1, 1, 1], 2));
    sync(&now.connection, vec![diff], SyncOptions::default()).unwrap();
    assert_eq!(exact(&now, "t", &["a", "b", "c"]).len(), 4);
    assert!(find().unwrap().is_same());
    run(&wanted.session(), "insert into t values ('x', null, 7)");
    let error = find().unwrap_err();
    assert!(
        error.message.contains("two rows with a = x, b = NULL"),
        "{error}"
    );
}

/// Tables without a key, others that write at the same time, and rows that
/// changed since.
#[test]
fn what_stands_in_the_way_is_said() {
    let now = File::new("create table t (a, b); insert into t values (1, 2), (1, 3)");
    let wanted = File::new("create table t (a, b); insert into t values (1, 2)");
    let find = |key: &[&str]| {
        let mut pair = pair("t", "t");
        pair.key = key.iter().map(|&name| name.into()).collect();
        compare(&now.connection, &wanted.connection, pair)
    };
    assert!(
        find(&[])
            .unwrap_err()
            .message
            .contains("Choose the columns")
    );
    let error = find(&["a"]).unwrap_err();
    assert!(error.message.contains("two rows with a = 1"), "{error}");
    let diff = find(&["a", "b"]).unwrap();
    assert_eq!(counts(&diff), [0, 0, 1]);

    let other = now.other();
    other.execute_batch("begin immediate").unwrap();
    let error = sync(&now.connection, vec![diff.clone()], SyncOptions::default()).unwrap_err();
    assert!(error.message.contains("locked"), "{error}");
    other
        .execute_batch("update t set b = '3' where b = 3; commit")
        .unwrap();
    // It reads the same, but is another value.
    let error = sync(&now.connection, vec![diff], SyncOptions::default()).unwrap_err();
    assert!(error.message.contains("Somebody changed"), "{error}");
    sync(
        &now.connection,
        vec![find(&["a", "b"]).unwrap()],
        SyncOptions::default(),
    )
    .unwrap();
    assert_eq!(all(&now.session(), "select a, b from t"), [["1", "2"]]);
}

const POSTGRES: &str = "(k bigint primary key, flag boolean, exact numeric, float double precision,
    single real, note text, fixed char(4), bytes bytea, day date, clock time, moment timestamp,
    stamp timestamptz, doc jsonb, id uuid, bits bit(4))";
const MYSQL: &str = "(k bigint primary key, flag boolean, exact decimal(40,20), `float` double,
    single float, note longtext character set utf8mb4, fixed char(4), bytes longblob, day date,
    clock time(6), moment datetime(6), stamp timestamp(6) null, doc json, id char(36), bits bit(4))";
const SQLITE: &str = "(k integer primary key, flag boolean, exact numeric, float real, single real,
    note text, fixed char(4), bytes blob, day date, clock time, moment datetime, stamp datetime,
    doc json, id uuid, bits text)";
const ROWS: &str = "
    (1, true, 1.50, 0.1, 0.1, 'é🦦', 'ab', BYTES, '2020-02-29', '10:00:00.5', '2020-01-01 10:00:00.25',
     '2020-06-01 10:00:00', '{\"b\": 1.0, \"a\": [100]}', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', BITS),
    (9007199254740993, false, -0.001, 1e300, -2.5, '', '', BYTES, '1999-12-31', '00:00:00',
     '1999-12-31 23:59:59', '1999-12-31 23:59:59', '[]', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a12', BITS),
    (-9223372036854775808, null, 123456789012345, -5e-324, 16777216, '007', '7', BYTES, null, null,
     null, null, '\"x\"', null, null)";

fn rows(place: Option<&Place>) -> String {
    let (bytes, bits) = match place {
        Some(place) if place.is_postgres() => ("'\\x00ff'", "'0101'"),
        Some(_) => ("x'00ff'", "b'0101'"),
        None => ("x'00ff'", "'0101'"),
    };
    ROWS.replace("BYTES", bytes).replace("BITS", bits)
}

/// The same rows in a server and a file are the same, and go either way.
#[test]
fn files_and_servers_have_the_same_rows() {
    for place in Place::all() {
        let schema = "compare_file";
        place.schema(schema);
        let types = if place.is_postgres() { POSTGRES } else { MYSQL };
        let set_zone = match place.is_postgres() {
            true => "set timezone = 'UTC'",
            false => "set time_zone = '+00:00'",
        };
        run(&place.session, set_zone);
        run(
            &place.session,
            &format!(
                "create table {schema}.t {types}; insert into {schema}.t values {}",
                rows(Some(&place))
            ),
        );
        let file = File::new(&format!(
            "create table t {SQLITE}; insert into t values {}",
            rows(None)
        ));
        let there = ObjectName::new(schema, "t");
        let here = ObjectName::new("main", "t");
        let to_file = TablePair::new(here.clone(), there.clone());
        let to_place = TablePair::new(there, here);
        let find = |now: &Connection, wanted: &Connection, pair: &TablePair| {
            compare(now, wanted, pair.clone()).unwrap_or_else(|error| panic!("{error}"))
        };
        for (now, wanted, pair) in [
            (&file.connection, &place.connection, &to_file),
            (&place.connection, &file.connection, &to_place),
        ] {
            let diff = find(now, wanted, pair);
            assert_eq!(diff.pair.columns.len(), 15, "{:?}", diff.pair.notes);
            assert!(diff.is_same(), "{:?}", diff.rows.read(None, 0, 9));
        }
        // From one side to the other, and from there back into another file.
        for (now, wanted, pair) in [
            (&file.connection, &place.connection, &to_file),
            (&place.connection, &file.connection, &to_place),
        ] {
            let empty = match now.driver().id() {
                "sqlite" => "delete from t".to_owned(),
                _ => format!("delete from {schema}.t"),
            };
            let session = now.open_session().recv_blocking().unwrap().unwrap();
            run(&session, &empty);
            let done = sync(now, vec![find(now, wanted, pair)], SyncOptions::default());
            assert_eq!(done.unwrap_or_else(|e| panic!("{e}")).inserted, 3);
            assert!(find(now, wanted, pair).is_same());
        }
        let read = "select typeof(k), k, typeof(exact), exact, typeof(bytes), hex(bytes), note, \
                    typeof(note) from t where k > 5";
        assert_eq!(
            all(&file.session(), read),
            [[
                "integer",
                "9007199254740993",
                "real",
                "-0.001",
                "blob",
                "00FF",
                "",
                "text"
            ]]
        );

        // What a server can't hold is said for each row.
        run(
            &file.session(),
            "insert into t (k, note, exact, moment, bytes) values
               (10, x'00', 1, null, null), (11, cast(x'61ff' as text), 1, null, null),
               (12, 'ok', 'abc', null, null), (13, 'ok', 1, 1577836800, null),
               (14, 'ok', 1, null, 'text'), (15, 'ok', 1, '2020-01-01T10:00Z', null)",
        );
        let diff = find(&place.connection, &file.connection, &to_place);
        assert_eq!(counts(&diff), [6, 0, 0]);
        let error = sync(&place.connection, vec![diff], SyncOptions::default()).unwrap_err();
        for part in [
            "5 rows of",
            "k = 10: note is a blob",
            "k = 11: note isn't valid text",
            "k = 12: exact isn't a number",
            "k = 13: moment isn't a date",
            "k = 14: bytes can't be written",
        ] {
            assert!(error.message.contains(part), "{error}");
        }
        run(&file.session(), "delete from t where k between 10 and 14");
        let diff = find(&place.connection, &file.connection, &to_place);
        sync(&place.connection, vec![diff], SyncOptions::default()).unwrap();
        let sql = format!("select moment from {schema}.t where k = 15");
        let moment = fetch(&place.session, &sql).unwrap();
        let moment = moment.iter().next().unwrap().string(0).unwrap();
        assert!(moment.starts_with("2020-01-01 10:00:00"), "{moment}");

        // And the other way round.
        let values = match place.is_postgres() {
            true => "(20, 0.12345678901234567890123, null), (21, 'NaN', null), (22, 1, 'NaN')",
            false => "(20, 0.12345678901234567890, null)",
        };
        run(
            &place.session,
            &format!(
                "insert into {schema}.t (k, exact, {}) values {values}",
                place.connection.dialect().quote_identifier("float")
            ),
        );
        let error = sync(
            &file.connection,
            vec![find(&file.connection, &place.connection, &to_file)],
            SyncOptions::default(),
        );
        let error = error.unwrap_err();
        assert!(
            error.message.contains("k = 20: exact has more digits"),
            "{error}"
        );
        if place.is_postgres() {
            assert!(
                error.message.contains("k = 22: float isn't a number"),
                "{error}"
            );
        }
        place.drop_schema(schema);
    }
}

/// Keys that both sides sort in their own ways.
#[test]
fn keys_of_files_and_servers_find_each_other() {
    for place in Place::all() {
        let schema = "compare_file_keys";
        place.schema(schema);
        let is_postgres = place.is_postgres();
        let (text, bytes, number) = match is_postgres {
            true => ("text collate \"en-x-icu\"", "bytea", "numeric"),
            false => (
                "varchar(40) character set utf8mb4 collate utf8mb4_bin",
                "varbinary(40)",
                "decimal(30,10)",
            ),
        };
        let blob = |hex: &str| match is_postgres {
            true => format!("'\\x{hex}'"),
            false => format!("x'{hex}'"),
        };
        let texts = [
            "a", "A", "b", "ä", "Z", "_", "10", "9", "é", "e\u{301}", "🦦", " x", "a-b",
        ];
        let quoted: Vec<_> = texts.iter().map(|text| format!("('{text}')")).collect();
        let numbers = "(9), (10), (-1.5), (9007199254740993), (0.1), (1000000)";
        let hexes = ["00", "ff", "0a", "61", "6100", ""];
        let blobs = |of: &dyn Fn(&str) -> String| {
            let all: Vec<_> = hexes.iter().map(|hex| format!("({})", of(hex))).collect();
            all.join(", ")
        };
        run(
            &place.session,
            &format!(
                "create table {schema}.a (k {text} primary key);
                 create table {schema}.b (k {number} primary key);
                 create table {schema}.c (k {bytes} primary key);
                 insert into {schema}.a values {};
                 insert into {schema}.b values {numbers};
                 insert into {schema}.c values {}",
                quoted.join(", "),
                blobs(&blob)
            ),
        );
        // Without a type, with the right one, and with one that sorts text
        // in another way.
        for kind in ["", "TYPE", "TYPE collate nocase"] {
            let of = |name: &str| kind.replace("TYPE", name);
            let file = File::new(&format!(
                "create table a (k {}); create table b (k {}); create table c (k {})",
                of("text"),
                of("numeric"),
                of("blob"),
            ));
            file.other()
                .execute_batch(&format!(
                    "insert into a (k) values {}; insert into b values {numbers}; \
                     insert into c values {}",
                    quoted.join(", "),
                    blobs(&|hex| format!("x'{hex}'"))
                ))
                .unwrap();
            for name in ["a", "b", "c"] {
                let there = ObjectName::new(schema, name);
                let here = ObjectName::new("main", name);
                let pairs = [
                    (
                        &file.connection,
                        &place.connection,
                        TablePair::new(here.clone(), there.clone()),
                    ),
                    (
                        &place.connection,
                        &file.connection,
                        TablePair::new(there, here),
                    ),
                ];
                for (now, wanted, mut pair) in pairs {
                    pair.key = vec!["k".into()];
                    let diff = compare(now, wanted, pair).unwrap_or_else(|e| panic!("{kind}: {e}"));
                    assert!(
                        diff.is_same(),
                        "{kind} {name}: {:?}",
                        diff.rows.read(None, 0, 9)
                    );
                }
            }
        }
        place.drop_schema(schema);
    }
}
