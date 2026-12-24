//! Showing, changing, and writing out rows of real tables.

mod common;

use common::{block_on, fetch, open, run};
use otterbase_core::{
    Connection, Core, Session, Stored, TransactionState, catalog::ObjectName, data::*,
};

struct Table {
    _core: Core,
    connection: Connection,
    session: Session,
    name: ObjectName,
}

/// Creates a schema with this name, which no other test uses, and runs `sql`
/// in it. The table to look at is `t` unless the test says otherwise.
fn table(schema: &str, sql: &str) -> Option<Table> {
    let (core, connection) = open(|_| {})?;
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    run(
        &session,
        &format!(
            "drop schema if exists \"{schema}\" cascade; create schema \"{schema}\"; \
             set search_path = \"{schema}\", public; {sql}"
        ),
    );
    Some(Table {
        _core: core,
        connection,
        session,
        name: ObjectName::new(schema, "t"),
    })
}

type Cells = Vec<Option<Stored>>;

impl Table {
    fn details(&self) -> TableDetails {
        let details = self.connection.describe_table(&self.name);
        details.recv_blocking().unwrap().unwrap().unwrap()
    }

    fn query(&self) -> TableQuery {
        TableQuery {
            table: self.name.clone(),
            columns: self.details().columns(),
            ..TableQuery::default()
        }
    }

    fn target(&self) -> EditTarget {
        self.target_showing(true).unwrap()
    }

    fn target_showing(&self, with_address: bool) -> Result<EditTarget, String> {
        let details = self.details();
        let names: Vec<_> = details
            .relation
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        EditTarget::find(&details, &names, with_address, self.connection.dialect())
    }

    fn rows(&self, query: &TableQuery) -> Vec<Cells> {
        let rows = fetch(
            &self.session,
            &query.select(self.connection.dialect()).unwrap(),
        );
        let rows = rows.unwrap();
        let columns = rows.columns().len();
        rows.iter()
            .map(|row| (0..columns).map(|ix| row.stored(ix)).collect())
            .collect()
    }

    fn save(&self, changes: Vec<Change>) -> Result<Vec<SavedRow>, SaveError> {
        self.save_on(&self.session, changes)
    }

    fn save_on(&self, session: &Session, changes: Vec<Change>) -> Result<Vec<SavedRow>, SaveError> {
        let expressions = self.query().expressions(self.connection.dialect());
        block_on(save(
            session,
            &self.target(),
            changes,
            expressions,
            None,
            None,
        ))
    }

    fn text(&self, sql: &str) -> String {
        fetch(&self.session, sql)
            .unwrap()
            .iter()
            .next()
            .unwrap()
            .text(0)
            .to_owned()
    }
}

fn some(text: &str) -> Option<Stored> {
    Some(text.into())
}

fn known(values: &[(&str, Option<&str>)]) -> Known {
    let values = values.iter();
    values
        .map(|(name, value)| ((*name).into(), value.map(Stored::from)))
        .collect()
}

fn set(values: &[(&str, &str)]) -> Vec<(String, NewValue)> {
    let values = values.iter();
    values
        .map(|(name, value)| ((*name).into(), NewValue::Text((*value).into())))
        .collect()
}

fn update(
    row: &[(&str, Option<&str>)],
    compared: &[(&str, Option<&str>)],
    to: &[(&str, &str)],
) -> Change {
    Change::Update {
        row: known(row),
        compared: known(compared),
        set: set(to),
    }
}

/// Type, and values as the server prints them.
const TYPES: &[(&str, &[&str])] = &[
    ("int2", &["-32768", "0"]),
    ("int4", &["2147483647"]),
    ("int8", &["9223372036854775807", "-9223372036854775808"]),
    (
        "numeric",
        &[
            "123456789012345678901234567890.123456789012345678901234567890",
            "1.10",
            "NaN",
            "Infinity",
        ],
    ),
    ("numeric(10,2)", &["-0.50"]),
    ("float4", &["0.1", "1e+20", "-Infinity"]),
    ("float8", &["0.1", "1.7976931348623157e+308", "NaN", "-0"]),
    ("money", &["$1,234.50", "-$0.01"]),
    (
        "text",
        &[
            "",
            " padded ",
            "it's \\ \"quoted\" $1 $$ %s",
            "a\nb\r\n\tc",
            "Žluťoučký 🦦",
            "NULL",
            "E'\\x'",
        ],
    ),
    ("varchar(5)", &["abc", "  x  "]),
    ("bpchar(5)", &["ab   ", "     "]),
    ("\"char\"", &["x"]),
    ("name", &["Some Name"]),
    ("bool", &["t", "f"]),
    (
        "date",
        &["2026-02-28", "0044-03-15 BC", "infinity", "10000-01-01"],
    ),
    ("time", &["23:59:59.999999", "24:00:00"]),
    ("timetz", &["12:00:00.5+05:30"]),
    ("timestamp", &["2026-10-25 02:30:00.123456", "-infinity"]),
    ("timestamptz(3)", &["2026-10-25 02:30:00.123+00"]),
    (
        "interval",
        &["1 year 2 mons -3 days +04:05:06.789", "-00:00:01"],
    ),
    (
        "json",
        &["{\"b\": 1,  \"a\":[1, null], \"b\": 2}", "null", "\"\""],
    ),
    ("jsonb", &["{\"a\": [1, 2.50, \"\\\\\"]}", "[]"]),
    ("jsonpath", &["$.\"a\"[*]?(@ > 1)"]),
    ("xml", &["<a b=\"1\">x &amp; y</a>"]),
    ("bytea", &["\\x", "\\x00ff27"]),
    ("bit(3)", &["101"]),
    ("varbit", &["", "10"]),
    ("uuid", &["a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"]),
    (
        "int4[]",
        &["{}", "{1,NULL,3}", "[0:1]={7,8}", "{{1,2},{3,4}}"],
    ),
    ("text[]", &["{\"a, b\",\"\",\"NULL\",NULL,\"\\\"\\\\\"}"]),
    ("bool[]", &["{t,f}"]),
    ("int4range", &["[1,10)", "empty", "(,5)"]),
    ("tstzrange", &["[\"2026-01-01 00:00:00+00\",)"]),
    ("int4multirange", &["{[1,2),[5,7)}"]),
    ("point", &["(1.5,-2)"]),
    ("box", &["(2,2),(1,1)"]),
    ("polygon", &["((0,0),(1,1),(1,0))"]),
    ("circle", &["<(0,0),5>"]),
    ("inet", &["10.0.0.1", "10.0.0.0/8", "::1"]),
    ("cidr", &["10.0.0.0/8"]),
    ("macaddr", &["08:00:2b:01:02:03"]),
    ("tsvector", &["'fat':2 'it''s':1"]),
    ("tsquery", &["'fat' & !'cat'"]),
    ("pg_lsn", &["16/B374D848"]),
    ("\"Mood's\"", &["so, so", "say \"no\"", "it's"]),
    ("price", &["9.99"]),
    ("address", &["(\"1 Main St\",\"a, \"\"b\"\"\")", "(,)"]),
    ("address[]", &["{\"(x,\\\"y z\\\")\"}"]),
    ("regclass", &["pg_catalog.pg_class"]),
];

#[test]
fn every_type_survives_insert_update_and_delete() {
    let mut sql = String::from(
        "create type \"Mood's\" as enum ('so, so', 'say \"no\"', 'it''s');
         create domain price as numeric(10,2) check (value > 0);
         create type address as (street text, \"house no\" text);
         create table t (id int primary key",
    );
    for (ix, (name, _)) in TYPES.iter().enumerate() {
        sql.push_str(&format!(", \"c {ix}\" {name}"));
    }
    sql.push(')');
    let Some(table) = table("data types", &sql) else {
        return;
    };
    // `regclass` prints names outside the search path with their schema.
    let session = &table.session;
    run(
        session,
        "set search_path = 'data types'; set timezone = 'UTC'",
    );
    let longest = TYPES.iter().map(|(_, values)| values.len()).max().unwrap();
    let value = |column: usize, row: usize| TYPES[column].1.get(row).copied();

    // Inserted, read again, and the same as what went in.
    let inserts = (0..longest).map(|row| Change::Insert {
        values: std::iter::once(("id".to_owned(), NewValue::Text(row.to_string())))
            .chain((0..TYPES.len()).map(|ix| (format!("c {ix}"), NewValue::from(value(ix, row)))))
            .collect(),
    });
    let expected = |row: usize| -> Cells {
        std::iter::once(some(&row.to_string()))
            .chain((0..TYPES.len()).map(|ix| value(ix, row).map(Stored::from)))
            .collect()
    };
    let compare = |saved: Vec<SavedRow>, row_of: &dyn Fn(usize) -> Cells| {
        for (row, saved) in saved.into_iter().enumerate() {
            let SavedRow::Now(cells) = saved else {
                panic!("{saved:?}");
            };
            for (ix, (cell, expected)) in cells.iter().zip(row_of(row)).enumerate() {
                if let (Some("regclass"), Some(text)) =
                    (TYPES.get(ix.wrapping_sub(1)).map(|t| t.0), &expected)
                {
                    assert!(text.ends_with(cell.as_deref().unwrap()));
                    continue;
                }
                assert_eq!(
                    *cell,
                    expected,
                    "row {row}, {:?}",
                    TYPES.get(ix.wrapping_sub(1))
                );
            }
        }
    };
    compare(table.save(inserts.collect()).unwrap(), &expected);

    // What the grid shows is the same as well, even with cutting turned on.
    let mut query = table.query();
    query.sort = vec![Sort {
        column: "id".into(),
        descending: false,
    }];
    let plain = table.rows(&query);
    query.cut_after = Some(1000);
    query.address = table.details().row_address(table.connection.dialect());
    for (plain, mut shown) in plain.iter().zip(table.rows(&query)) {
        assert_eq!(
            shown.pop().unwrap().unwrap(),
            "0".repeat(TYPES.len() + 1).into()
        );
        shown.truncate(plain.len());
        assert_eq!(*plain, shown);
    }

    // Every column can be compared, cleared, and set again.
    let names: Vec<_> = (0..TYPES.len()).map(|ix| format!("c {ix}")).collect();
    let originals = |row: usize| -> Known {
        let cells = plain[row][1..].iter().cloned();
        names.iter().cloned().zip(cells).collect()
    };
    let id = |row: usize| known(&[("id", Some(row.to_string().as_str()))]);
    let cleared = (0..longest).map(|row| Change::Update {
        row: id(row),
        compared: originals(row),
        set: names
            .iter()
            .map(|name| (name.clone(), NewValue::Null))
            .collect(),
    });
    table.save(cleared.collect()).unwrap();
    let filled = (0..longest).map(|row| Change::Update {
        row: id(row),
        compared: names.iter().map(|name| (name.clone(), None)).collect(),
        set: originals(row)
            .into_iter()
            .map(|(name, value)| (name, NewValue::from(value.as_deref())))
            .collect(),
    });
    compare(table.save(filled.collect()).unwrap(), &expected);

    // The written SQL builds the same rows again.
    let columns: Vec<_> = table
        .query()
        .columns
        .into_iter()
        .map(|column| OutputColumn {
            name: column.name,
            type_name: column.type_name,
            category: column.category,
        })
        .collect();
    for rows_per_statement in [1, 100] {
        let format = Format::Insert {
            table: SqlTarget::new(ObjectName::new("", "t")),
            rows_per_statement,
        };
        let rows = plain
            .iter()
            .map(|row| row.iter().map(Option::as_deref).collect::<Vec<_>>());
        let script = RowWriter::new(format, &columns, table.connection.dialect()).write_all(rows);
        run(session, &format!("delete from t; {script}"));
        let mut query = table.query();
        query.sort = vec![Sort {
            column: "id".into(),
            descending: false,
        }];
        assert_eq!(table.rows(&query), plain);
    }

    let deletes = (0..longest).map(|row| Change::Delete {
        row: id(row),
        compared: originals(row),
    });
    let saved = table.save(deletes.collect()).unwrap();
    assert!(saved.iter().all(|row| *row == SavedRow::Deleted));
    assert_eq!(table.text("select count(*) from t"), "0");
}

#[test]
fn describes_a_table() {
    let Some(table) = table(
        "Data Describe",
        r#"create type mood as enum ('b', 'a');
           create table "t" (
               a int, "B" int not null, c mood, d int generated always as identity,
               e int not null, f text,
               primary key ("B", a), unique (e), unique (f)
           );
           create unique index on t (d) where d > 5;
           create unique index on t ((e + 1));
           create table child (x int, y int, foreign key (y, x) references t ("B", a));
           create table parent (id int primary key);
           alter table t add foreign key (e) references parent;"#,
    ) else {
        return;
    };
    let details = table.details();
    assert_eq!(
        details.keys,
        [vec!["B".to_owned(), "a".into()], vec!["e".into()]]
    );
    assert_eq!(details.labels["c"], ["b", "a"]);
    assert_eq!(details.referenced_by.len(), 1);
    let reference = &details.referenced_by[0];
    assert_eq!(reference.table.name, "child");
    assert_eq!(reference.key.columns, ["y", "x"]);
    assert_eq!(reference.key.referenced_columns, ["B", "a"]);
    assert_eq!(details.relation.foreign_keys[0].references.name, "parent");
    assert!(details.may_insert && details.may_delete);
    assert_eq!(details.may_update.len(), 6);
    let missing = table
        .connection
        .describe_table(&ObjectName::new("nowhere", "t"));
    assert_eq!(missing.recv_blocking().unwrap().unwrap(), None);
}

#[test]
fn the_server_has_the_last_word_on_saved_rows() {
    let Some(table) = table(
        "data saved",
        "create table t (id int generated always as identity primary key, name text,
             upper text generated always as (upper(name)) stored,
             made timestamptz default now(), changes int default 0);
         create function bump() returns trigger language plpgsql as
             'begin new.changes := old.changes + 1; return new; end';
         create trigger count before update on t for each row execute function bump();",
    ) else {
        return;
    };
    let saved = table
        .save(vec![
            Change::Insert {
                values: set(&[("name", "a")]),
            },
            Change::Insert { values: Vec::new() },
            Change::Insert {
                values: vec![
                    ("made".into(), NewValue::Null),
                    ("changes".into(), NewValue::Default),
                ],
            },
        ])
        .unwrap();
    let SavedRow::Now(first) = &saved[0] else {
        panic!()
    };
    assert_eq!(first[..3], [some("1"), some("a"), some("A")]);
    assert!(first[3].is_some());
    assert!(matches!(&saved[2], SavedRow::Now(row) if row[3].is_none() && row[4] == some("0")));
    let saved = table
        .save(vec![update(
            &[("id", Some("1"))],
            &[("name", Some("a"))],
            &[("name", "b")],
        )])
        .unwrap();
    assert!(matches!(&saved[0], SavedRow::Now(row) if row[2] == some("B") && row[4] == some("1")));

    // The server refuses to set what it computes, and nothing else is saved.
    let error = table.save(vec![
        update(&[("id", Some("1"))], &[], &[("name", "c")]),
        update(&[("id", Some("2"))], &[], &[("upper", "X")]),
    ]);
    assert!(
        matches!(
            error,
            Err(SaveError::Failed {
                change: Some(1),
                ..
            })
        ),
        "{error:?}"
    );
    assert_eq!(table.text("select name from t where id = 1"), "b");
}

#[test]
fn values_too_long_are_refused_not_cut() {
    let Some(table) = table(
        "data long",
        "create table t (id int primary key, a varchar(3), b numeric(4,1)); insert into t values (1, 'x', 1)",
    ) else {
        return;
    };
    let error = table.save(vec![update(&[("id", Some("1"))], &[], &[("a", "abcd")])]);
    assert!(error.unwrap_err().to_string().contains("too long"));
    assert_eq!(table.text("select a from t"), "x");
}

#[test]
fn conflicts_undo_everything_and_are_all_listed() {
    let Some(table) = table(
        "data conflicts",
        "create table t (id int primary key, a text, b text);
         insert into t values (1, 'a', 'b'), (2, 'a', 'b'), (3, 'a', 'b'), (4, 'a', 'b');",
    ) else {
        return;
    };
    let other = table
        .connection
        .open_session()
        .recv_blocking()
        .unwrap()
        .unwrap();
    run(
        &other,
        "update \"data conflicts\".t set a = 'theirs' where id = 2; \
                 delete from \"data conflicts\".t where id = 3; \
                 update \"data conflicts\".t set b = 'theirs' where id = 4",
    );
    let change = |id: &str| update(&[("id", Some(id))], &[("a", Some("a"))], &[("a", "mine")]);
    let error = table.save(vec![
        change("1"),
        change("2"),
        change("3"),
        change("4"),
        Change::Delete {
            row: known(&[("id", Some("4"))]),
            compared: known(&[("a", Some("a")), ("b", Some("b"))]),
        },
    ]);
    let Err(SaveError::Conflicts(conflicts)) = error else {
        panic!("{error:?}");
    };
    let now = |id: &str, a: &str, b: &str| ConflictKind::Changed(vec![some(id), some(a), some(b)]);
    // The change to b doesn't concern whoever changes only a.
    assert_eq!(
        conflicts,
        [
            Conflict {
                change: 1,
                kind: now("2", "theirs", "b")
            },
            Conflict {
                change: 2,
                kind: ConflictKind::Gone
            },
            Conflict {
                change: 4,
                kind: now("4", "mine", "theirs")
            },
        ]
    );
    assert_eq!(
        table.text("select string_agg(a, ',' order by id) from t"),
        "a,theirs,a"
    );
}

#[test]
fn composite_keys_can_change() {
    let Some(table) = table(
        "data keys",
        r#"create table t ("Key 1" int, "k""2" date, v text, primary key ("Key 1", "k""2"));
           insert into t values (1, '2026-01-01', 'x'), (1, '2026-01-02', 'y');"#,
    ) else {
        return;
    };
    let row = [("Key 1", Some("1")), ("k\"2", Some("2026-01-02"))];
    let saved = table
        .save(vec![update(&row, &[], &[("Key 1", "5"), ("v", "z")])])
        .unwrap();
    assert_eq!(
        saved,
        [SavedRow::Now(vec![
            some("5"),
            some("2026-01-02"),
            some("z")
        ])]
    );
    assert_eq!(table.text("select v from t where \"Key 1\" = 1"), "x");
    // Taken already.
    let row = [("Key 1", Some("5")), ("k\"2", Some("2026-01-02"))];
    let error = table.save(vec![update(
        &row,
        &[],
        &[("Key 1", "1"), ("k\"2", "2026-01-01")],
    )]);
    assert!(error.unwrap_err().to_string().contains("duplicate key"));
}

#[test]
fn rows_without_a_key() {
    let Some(table) = table(
        "data address",
        "create table t (a int, b text); insert into t values (1, 'x'), (1, 'x'), (2, null);
         create table p (a int, b text) partition by list (a);
         create table p1 partition of p for values in (1);
         create table p2 partition of p for values in (2);
         insert into p values (1, 'x'), (2, 'x');",
    ) else {
        return;
    };
    assert!(
        table
            .target_showing(false)
            .unwrap_err()
            .contains("no primary key")
    );
    let query = TableQuery {
        address: table.details().row_address(table.connection.dialect()),
        ..table.query()
    };
    let rows = table.rows(&query);
    let change = |row: &Cells, to: &str| Change::Update {
        row: vec![
            ("tableoid".into(), row[2].clone()),
            ("ctid".into(), row[3].clone()),
        ],
        compared: vec![("a".into(), row[0].clone()), ("b".into(), row[1].clone())],
        set: set(&[("b", to)]),
    };
    // Of two equal rows, only the one meant is changed.
    let saved = table.save(vec![change(&rows[1], "y")]).unwrap();
    assert_eq!(saved, [SavedRow::Now(vec![some("1"), some("y")])]);
    assert_eq!(
        table.text("select string_agg(b, ',' order by b) from t"),
        "x,y"
    );
    // Its address is an old one now.
    let error = table.save(vec![change(&rows[1], "z")]);
    let Err(SaveError::Conflicts(conflicts)) = error else {
        panic!("{error:?}")
    };
    assert_eq!(conflicts[0].kind, ConflictKind::Gone);

    // Rows of different partitions can have the same address.
    let table = Table {
        name: ObjectName::new("data address", "p"),
        ..table
    };
    let rows = table.rows(&TableQuery {
        address: table.details().row_address(table.connection.dialect()),
        ..table.query()
    });
    assert_eq!(rows[0][3], rows[1][3]);
    table.save(vec![change(&rows[1], "moved")]).unwrap();
    assert_eq!(table.text("select b from p where a = 2"), "moved");
    assert_eq!(table.text("select b from p where a = 1"), "x");
}

#[test]
fn a_key_that_children_repeat_is_not_trusted() {
    let Some(table) = table(
        "data children",
        "create table t (id int primary key, a text); create table u () inherits (t);
         insert into t values (1, 'x'); insert into u values (1, 'x');",
    ) else {
        return;
    };
    let error = table.save(vec![update(
        &[("id", Some("1"))],
        &[("a", Some("x"))],
        &[("a", "y")],
    )]);
    let Err(SaveError::Conflicts(conflicts)) = error else {
        panic!("{error:?}")
    };
    assert_eq!(conflicts[0].kind, ConflictKind::Several(2));
    assert_eq!(table.text("select count(*) from t where a = 'x'"), "2");
}

#[test]
fn saving_inside_an_open_transaction_joins_it() {
    let Some(table) = table(
        "data transaction",
        "create table t (id int primary key, a text); insert into t values (1, 'x')",
    ) else {
        return;
    };
    let change = |from, to| update(&[("id", Some("1"))], &[("a", Some(from))], &[("a", to)]);
    run(&table.session, "begin");
    table.save(vec![change("x", "y")]).unwrap();
    // A conflict takes back only itself.
    assert!(table.save(vec![change("x", "z")]).is_err());
    assert_eq!(table.text("select a from t"), "y");
    assert_eq!(table.text("select current_setting('lock_timeout')"), "0");
    run(&table.session, "rollback");
    assert_eq!(table.text("select a from t"), "x");

    run(&table.session, "begin");
    assert!(fetch(&table.session, "select 1/0").is_err());
    let error = table.save(vec![change("x", "y")]).unwrap_err();
    assert!(error.to_string().contains("has failed"));
}

#[test]
fn saving_can_start_a_transaction_that_stays_open() {
    let Some(table) = table(
        "data begin",
        "create table t (id int primary key, a text); insert into t values (1, 'x')",
    ) else {
        return;
    };
    let save_by_hand = |from, to| {
        let change = update(&[("id", Some("1"))], &[("a", Some(from))], &[("a", to)]);
        let (target, begin) = (table.target(), Some("begin".to_owned()));
        let expressions = table.query().expressions(table.connection.dialect());
        block_on(save(
            &table.session,
            &target,
            vec![change],
            expressions,
            None,
            begin,
        ))
    };
    // If nothing is saved, nothing is left open.
    assert!(save_by_hand("other", "y").is_err());
    assert_eq!(table.session.transaction(), TransactionState::None);
    save_by_hand("x", "y").unwrap();
    save_by_hand("y", "z").unwrap();
    assert_eq!(table.session.transaction(), TransactionState::Open);
    run(&table.session, "rollback");
    assert_eq!(table.text("select a from t"), "x");
}

#[test]
fn deferred_constraints_fail_at_the_end_and_undo_everything() {
    let Some(table) = table(
        "data deferred",
        "create table t (id int primary key, up int references t deferrable initially deferred);
         insert into t values (1, null)",
    ) else {
        return;
    };
    let error = table.save(vec![Change::Insert {
        values: set(&[("id", "2"), ("up", "9")]),
    }]);
    assert!(
        matches!(error, Err(SaveError::Failed { change: None, .. })),
        "{error:?}"
    );
    assert_eq!(table.text("select count(*) from t"), "1");
    // The session is usable again.
    table
        .save(vec![Change::Insert {
            values: set(&[("id", "2"), ("up", "1")]),
        }])
        .unwrap();
}

#[test]
fn permissions_and_policies() {
    let Some(table) = table(
        "data policies",
        "drop role if exists otterbase_grid_reader; create role otterbase_grid_reader;
         create table t (id int primary key, owner text, note text);
         insert into t values (1, 'me', 'a'), (2, 'you', 'b');
         alter table t enable row level security;
         create policy see on t for select using (true);
         create policy change on t for update using (owner = 'me');
         create policy add on t for insert with check (owner = 'me');
         grant usage on schema \"data policies\" to otterbase_grid_reader;
         grant select, insert, update (note) on t to otterbase_grid_reader;",
    ) else {
        return;
    };
    let session = &table.session;
    run(session, "set role otterbase_grid_reader");
    let change = |id, to| update(&[("id", Some(id))], &[], &[("note", to)]);
    table.save(vec![change("1", "c")]).unwrap();
    let error = table
        .save(vec![change("1", "d"), change("2", "d")])
        .unwrap_err();
    assert!(error.to_string().contains("row policy"), "{error}");
    let error = table.save(vec![Change::Insert {
        values: set(&[("id", "3"), ("owner", "you")]),
    }]);
    assert!(
        error
            .unwrap_err()
            .to_string()
            .contains("row-level security")
    );
    let error = table.save(vec![update(&[("id", Some("1"))], &[], &[("owner", "x")])]);
    assert!(error.unwrap_err().to_string().contains("permission denied"));
    assert_eq!(
        table.text("select string_agg(note, ',' order by id) from t"),
        "c,b"
    );

    // The privileges of whoever looks are part of the description.
    run(
        table.connection.metadata(),
        "set role otterbase_grid_reader",
    );
    let details = table.details();
    assert!(details.may_insert && !details.may_delete);
    assert_eq!(details.may_update.iter().collect::<Vec<_>>(), ["note"]);
    run(
        session,
        "reset role; drop owned by otterbase_grid_reader; drop role otterbase_grid_reader",
    );
}

#[test]
fn a_held_lock_does_not_block_forever_and_text_settings_are_checked() {
    let Some(table) = table(
        "data settings",
        "create table t (id int primary key, d date); insert into t values (1, '2026-04-03')",
    ) else {
        return;
    };
    let settings = block_on(text_settings(&table.session)).unwrap();
    run(&table.session, "set datestyle = 'German, MDY'");
    let change = update(&[("id", Some("1"))], &[], &[("d", "04.03.2026")]);
    let expressions = vec!["d".to_owned()];
    let error = block_on(save(
        &table.session,
        &table.target(),
        vec![change],
        expressions,
        Some(settings),
        None,
    ));
    assert!(error.unwrap_err().to_string().contains("settings"));
}

#[test]
fn filters_sorts_and_groups_on_the_server() {
    let Some(table) = table(
        "data filter",
        "create table t (id int primary key, name text, doc json, at date, tags text[], ok bool);
         insert into t values
           (1, 'Otter 100%', '{\"a\":1}', '2026-01-01', '{a,b}', true),
           (2, 'otter_x', null, '2026-02-01', null, false),
           (3, null, '[]', null, '{}', null),
           (4, 'Badger', '[]', '2026-03-01', '{a}', true);
         create table big (id int primary key, a text, b bytea, c jsonb);
         insert into big values (1, repeat('é', 5000), decode(repeat('ab', 5000), 'hex'),
                                 to_jsonb(array(select g from generate_series(1, 5000) g))),
                                (2, 'x', '\\x00', '1')",
    ) else {
        return;
    };
    let ids = |conditions: Vec<Condition>, any: bool, sql: &str| {
        let query = TableQuery {
            filter: Filter {
                conditions,
                any,
                sql: sql.into(),
            },
            sort: vec![Sort {
                column: "id".into(),
                descending: true,
            }],
            ..table.query()
        };
        let rows = table.rows(&query);
        rows.into_iter()
            .map(|row| row[0].clone().unwrap().text)
            .collect::<Vec<_>>()
            .join("")
    };
    use Operator::*;
    for (column, operator, value, found) in [
        ("name", Contains, "OTTER", "21"),
        ("name", Contains, "0%", "1"),
        ("name", StartsWith, "otter_", "2"),
        ("name", IsNot, "Badger", "321"),
        ("name", Matches, "^b.*r$", "4"),
        ("name", In, "Badger, otter_x", "42"),
        ("doc", Is, "[]", "43"),
        ("doc", Contains, "\"A\"", "1"),
        ("at", Between, "2026-01-15 .. 2026-03-01", "42"),
        ("at", Contains, "-02-", "2"),
        ("at", IsNull, "", "3"),
        ("tags", Is, "{a}", "4"),
        ("ok", Is, "true", "41"),
        ("id", GreaterOrEqual, "3", "43"),
        ("id", NotIn, "1, 2", "43"),
    ] {
        assert_eq!(
            ids(vec![Condition::new(column, operator, value)], false, ""),
            found,
            "{column} {operator:?} {value}"
        );
    }
    let two = || {
        vec![
            Condition::new("id", Less, "3"),
            Condition::new("ok", Is, "true"),
        ]
    };
    assert_eq!(ids(two(), false, ""), "1");
    assert_eq!(ids(two(), true, ""), "421");
    assert_eq!(ids(two(), true, "name ilike 'o%' or false -- end"), "21");

    let dialect = table.connection.dialect();
    let query = TableQuery {
        filter: Filter {
            conditions: two(),
            ..Filter::default()
        },
        ..table.query()
    };
    assert_eq!(table.text(&query.count(dialect).unwrap()), "1");
    let grouping = Grouping {
        by: vec!["ok".into()],
        aggregates: Function::ALL
            .into_iter()
            .map(|function| Aggregate {
                function,
                column: "id".into(),
            })
            .chain([Aggregate {
                function: Function::Distinct,
                column: "doc".into(),
            }])
            .collect(),
    };
    let rows = fetch(
        &table.session,
        &table.query().group(&grouping, dialect).unwrap(),
    )
    .unwrap();
    let first: Vec<_> = (0..9)
        .map(|ix| rows.iter().next().unwrap().text(ix).to_owned())
        .collect();
    assert_eq!(
        first,
        ["t", "2", "2", "2", "5", "2.5000000000000000", "1", "4", "2"]
    );

    // Only the start of large values travels, and rows say which were cut.
    let table = Table {
        name: ObjectName::new("data filter", "big"),
        ..table
    };
    let query = TableQuery {
        cut_after: Some(8000),
        ..table.query()
    };
    let rows = table.rows(&query);
    assert_eq!(
        rows[0][4].as_deref(),
        Some("0101"),
        "jsonb is judged by its stored size"
    );
    assert_eq!(rows[0][1].as_ref().unwrap().chars().count(), 1000);
    let query = TableQuery {
        cut_after: Some(4000),
        ..table.query()
    };
    let rows = table.rows(&query);
    assert_eq!(rows[0][4].as_deref(), Some("0111"));
    assert_eq!(rows[0][2].as_ref().unwrap().len(), 2002);
    assert_eq!(
        rows[1][1..],
        [some("x"), some("\\x00"), some("1"), some("0000")]
    );
}
