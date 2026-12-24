//! Showing, changing, and writing out rows of real tables.

use otterbase_core::{Connection, Session, Stored, TransactionState, catalog::ObjectName, data::*};

use super::{Server, each, series};
use crate::common::{block_on, fetch, run};

type Cells = Vec<Option<Stored>>;

/// The table `t` of the test's database, unless the test says otherwise.
struct Table {
    connection: Connection,
    session: Session,
    name: ObjectName,
}

impl Table {
    fn new(server: &Server, sql: &str) -> Self {
        let connection = server.open(|_| {});
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        run(&session, sql);
        let database = fetch(&session, "select database()").unwrap();
        Self {
            name: ObjectName::new(database.iter().next().unwrap().text(0), "t"),
            connection,
            session,
        }
    }

    fn named(self, name: &str) -> Self {
        Self {
            name: ObjectName::new(&self.name.schema, name),
            ..self
        }
    }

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

    fn target(&self) -> Result<EditTarget, String> {
        let details = self.details();
        let names = details.relation.columns.iter().map(|c| c.name.as_str());
        let names: Vec<_> = names.collect();
        EditTarget::find(&details, &names, true, self.connection.dialect())
    }

    fn rows(&self, query: &TableQuery) -> Vec<Cells> {
        self.all(&query.select(self.connection.dialect()).unwrap())
    }

    fn all(&self, sql: &str) -> Vec<Cells> {
        let rows = fetch(&self.session, sql).unwrap();
        let columns = rows.columns().len();
        rows.iter()
            .map(|row| (0..columns).map(|ix| row.stored(ix)).collect())
            .collect()
    }

    fn text(&self, sql: &str) -> String {
        self.all(sql)[0][0].clone().unwrap().text
    }

    fn save(&self, changes: Vec<Change>) -> Result<Vec<SavedRow>, SaveError> {
        self.save_with(changes, None, None)
    }

    fn save_with(
        &self,
        changes: Vec<Change>,
        settings: Option<Vec<String>>,
        begin: Option<String>,
    ) -> Result<Vec<SavedRow>, SaveError> {
        let expressions = self.query().expressions(self.connection.dialect());
        let target = self.target().unwrap();
        block_on(save(
            &self.session,
            &target,
            changes,
            expressions,
            settings,
            begin,
        ))
    }

    fn conflicts(&self, changes: Vec<Change>) -> Vec<(usize, ConflictKind)> {
        match self.save(changes) {
            Err(SaveError::Conflicts(conflicts)) => {
                conflicts.into_iter().map(|c| (c.change, c.kind)).collect()
            }
            other => panic!("{other:?}"),
        }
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

fn insert(values: &[(&str, &str)]) -> Change {
    Change::Insert {
        values: set(values),
    }
}

/// Type, and values as the server prints them.
const TYPES: &[(&str, &[&str])] = &[
    ("tinyint", &["-128", "0"]),
    ("tinyint(1)", &["1", "0"]),
    ("smallint unsigned", &["65535"]),
    ("mediumint", &["-8388608"]),
    ("int(6) unsigned zerofill", &["000042"]),
    ("bigint", &["-9223372036854775808"]),
    ("bigint unsigned", &["18446744073709551615"]),
    (
        "decimal(65,30)",
        &["12345678901234567890123456789012345.123456789012345678901234567890"],
    ),
    ("decimal(10,2)", &["-0.50"]),
    ("float", &["0.333333", "1e20", "-0.1"]),
    ("double", &["0.1", "1.7976931348623157e308", "-1e-20"]),
    ("year", &["1901", "2155"]),
    ("bit(1)", &["1"]),
    ("bit(10)", &["0100000010"]),
    (
        "text",
        &[
            "",
            " padded ",
            "it's \\ \"quoted\" $1 `x` %s",
            "a\nb\r\n\tc",
            "Žluťoučký 🦦",
            "NULL",
            "0x41",
            "\\'",
        ],
    ),
    ("char(5)", &["abc", "  x"]),
    ("varchar(5)", &["  x  ", "Abc"]),
    ("varchar(20) character set latin1", &["Müller"]),
    ("varchar(20) collate utf8mb4_bin", &["a", "A "]),
    ("longtext", &["x"]),
    ("date", &["2026-02-28", "9999-12-31"]),
    ("time", &["23:59:59", "-838:59:59"]),
    ("time(6)", &["00:00:00.000001"]),
    ("datetime", &["2026-10-25 02:30:00"]),
    ("datetime(3)", &["2026-10-25 02:30:00.123"]),
    ("timestamp(6)", &["2026-10-25 02:30:00.123456"]),
    (
        "json",
        &["{\"a\": [1, null, \"\\\\\\\"\"]}", "null", "\"\""],
    ),
    ("binary(3)", &["0x610000"]),
    ("varbinary(9)", &["0x", "0x00FF27"]),
    ("blob", &["0x5C27", "0x"]),
    (
        "enum('a','it''s','b, c','x\\\\y')",
        &["it's", "x\\y", "b, c"],
    ),
    ("set('a','b')", &["a,b", ""]),
    (
        "geometry",
        &["0x000000000101000000000000000000F03F0000000000000040"],
    ),
];

const MARIA_TYPES: &[(&str, &[&str])] = &[
    ("uuid", &["a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"]),
    ("inet4", &["10.0.0.1"]),
    ("inet6", &["::1"]),
];

#[test]
fn every_type_survives_insert_update_and_delete() {
    each("data_types", |server| {
        let mut types = TYPES.to_vec();
        if server.is_maria {
            types.extend(MARIA_TYPES);
        }
        let mut sql = String::from("create table t (id int primary key");
        for (ix, (name, _)) in types.iter().enumerate() {
            sql.push_str(&format!(", `c {ix}` {name} null"));
        }
        let table = Table::new(server, &format!("{sql})"));
        let longest = types.iter().map(|(_, values)| values.len()).max().unwrap();
        let value = |column: usize, row: usize| types[column].1.get(row).copied();
        let names: Vec<_> = (0..types.len()).map(|ix| format!("c {ix}")).collect();

        let inserts = (0..longest).map(|row| Change::Insert {
            values: std::iter::once(("id".to_owned(), NewValue::Text(row.to_string())))
                .chain((0..types.len()).map(|ix| (names[ix].clone(), value(ix, row).into())))
                .collect(),
        });
        let compare = |saved: Vec<SavedRow>| {
            assert_eq!(saved.len(), longest);
            for (row, saved) in saved.into_iter().enumerate() {
                let SavedRow::Now(cells) = saved else {
                    panic!("{saved:?}");
                };
                assert_eq!(cells[0], some(&row.to_string()));
                for (ix, cell) in cells[1..].iter().enumerate() {
                    assert_eq!(
                        cell.as_deref(),
                        value(ix, row),
                        "row {row}, {:?}",
                        types[ix]
                    );
                }
            }
        };
        compare(table.save(inserts.collect()).unwrap());

        // What the grid shows is the same as well, even with cutting turned on.
        let mut query = table.query();
        query.sort = vec![Sort {
            column: "id".into(),
            descending: false,
        }];
        let plain = table.rows(&query);
        query.cut_after = Some(1000);
        for (plain, mut shown) in plain.iter().zip(table.rows(&query)) {
            assert_eq!(
                shown.pop().unwrap().unwrap(),
                "0".repeat(types.len() + 1).into()
            );
            assert_eq!(*plain, shown);
        }

        // Each value is found by a filter and each kind of comparison.
        let mut query = table.query();
        for (ix, (type_name, values)) in types.iter().enumerate() {
            for (row, value) in values.iter().enumerate() {
                let is = |operator| Condition::new(names[ix].clone(), operator, *value);
                let mut operators = vec![Operator::Is];
                // Lists are divided by commas, and a pattern has no end.
                if !value.contains([',', '\'', '"']) && !value.is_empty() {
                    operators.extend([Operator::Contains, Operator::StartsWith]);
                }
                for operator in operators {
                    query.filter.conditions = vec![is(operator)];
                    let found = table.rows(&query);
                    assert!(
                        found
                            .iter()
                            .any(|cells| cells[0].as_deref() == Some(row.to_string().as_str())),
                        "{type_name} {operator:?} {value:?}"
                    );
                }
            }
        }

        // Every column can be compared, cleared, and set again.
        let originals = |row: usize| -> Known {
            names
                .iter()
                .cloned()
                .zip(plain[row][1..].iter().cloned())
                .collect()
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
        compare(table.save(filled.collect()).unwrap());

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
            let dialect = table.connection.dialect();
            let script = RowWriter::new(format, &columns, dialect).write_all(rows);
            run(&table.session, &format!("delete from t; {script}"));
            assert_eq!(table.all("select * from t order by id"), plain);
        }

        let deletes = (0..longest).map(|row| Change::Delete {
            row: id(row),
            compared: originals(row),
        });
        let saved = table.save(deletes.collect()).unwrap();
        assert!(saved.iter().all(|row| *row == SavedRow::Deleted));
        assert_eq!(table.text("select count(*) from t"), "0");
    });
}

#[test]
fn describes_a_table() {
    each("data_describe", |server| {
        let table = Table::new(
            server,
            "create table parent (id int primary key);
             create table t (
                 a int, B int not null, c enum('b', 'it''s', 'x\\\\y'), d int not null, e int not null,
                 f varchar(300), g varchar(300) not null, h float not null,
                 primary key (B, a), unique (d, e), unique nulls (f), unique prefix (g(10)),
                 unique approximate (h), unique e (e),
                 foreign key (e) references parent (id)
             );
             create table child (x int, y int, foreign key (y, x) references t (B, a));
             create table plain (id int primary key) engine = MyISAM;
             create view v as select * from t",
        );
        let details = table.details();
        let keys: Vec<_> = details.keys.iter().map(|key| key.join(" ")).collect();
        assert_eq!(keys, ["B a", "e", "d e"]);
        assert_eq!(details.labels["c"], ["b", "it's", "x\\y"]);
        assert_eq!(details.referenced_by.len(), 1);
        let reference = &details.referenced_by[0];
        assert_eq!(reference.table.name, "child");
        assert_eq!(reference.key.columns, ["y", "x"]);
        assert_eq!(reference.key.referenced_columns, ["B", "a"]);
        assert_eq!(details.relation.foreign_keys[0].references.name, "parent");
        assert!(details.may_insert && details.may_delete && !details.is_final);
        assert_eq!(details.may_update.len(), 8);
        let missing = table
            .connection
            .describe_table(&ObjectName::new("nowhere", "t"));
        assert_eq!(missing.recv_blocking().unwrap().unwrap(), None);
        let table = table.named("v");
        assert!(table.target().unwrap_err().contains("is a view"));
        assert!(table.named("plain").details().is_final);
    });
}

#[test]
fn permissions_come_from_the_server() {
    each("data_permissions", |server| {
        let user = "otter_data";
        let table = Table::new(
            server,
            &format!(
                "create table t (id int primary key, a int, b int);
                 drop user if exists {user}; drop role if exists otter_changes;
                 create user {user}; create role otter_changes;
                 grant select, update (a) on t to {user};
                 grant insert, delete on t to otter_changes; grant otter_changes to {user};"
            ),
        );
        let open = || {
            let connection = server.open(|profile| profile.params.user = user.into());
            let details = connection.describe_table(&table.name);
            details.recv_blocking().unwrap().unwrap().unwrap()
        };
        let details = open();
        assert!(!details.may_insert && !details.may_delete);
        assert_eq!(details.may_update.iter().collect::<Vec<_>>(), ["a"]);
        let default = match server.is_maria {
            true => format!("set default role otter_changes for {user}"),
            false => format!("set default role otter_changes to {user}"),
        };
        run(&table.session, &default);
        let details = open();
        assert!(details.may_insert && details.may_delete);
        run(
            &table.session,
            &format!("drop user {user}; drop role otter_changes"),
        );
    });
}

#[test]
fn the_server_has_the_last_word_on_saved_rows() {
    each("data_saved", |server| {
        let table = Table::new(
            server,
            "create table t (id int auto_increment primary key, name varchar(9),
                 upper varchar(9) as (upper(name)) stored, changes int default 0);
             create trigger count_them before update on t for each row
                 set new.changes = old.changes + 1;",
        );
        let saved = table.save(vec![
            insert(&[("name", "a")]),
            insert(&[]),
            insert(&[("id", "0")]),
            insert(&[("id", "050"), ("name", "b")]),
            Change::Insert {
                values: vec![
                    ("id".into(), NewValue::Default),
                    ("changes".into(), NewValue::Null),
                ],
            },
        ]);
        let ids: Vec<_> = saved
            .unwrap()
            .into_iter()
            .map(|row| match row {
                SavedRow::Now(cells) => cells,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(ids[0], [some("1"), some("a"), some("A"), some("0")]);
        assert_eq!(ids[1], [some("2"), None, None, some("0")]);
        assert_eq!(ids[2][0], some("3"));
        assert_eq!(ids[3][0], some("50"));
        assert_eq!(ids[4], [some("51"), None, None, None]);

        // Here a 0 is a 0, and the last number belongs to another row.
        run(
            &table.session,
            "set sql_mode = concat(@@sql_mode, ',NO_AUTO_VALUE_ON_ZERO')",
        );
        let saved = table.save(vec![insert(&[("id", "0"), ("name", "zero")])]);
        assert!(matches!(&saved.unwrap()[0], SavedRow::Now(row) if row[1] == some("zero")));

        let change = update(
            &[("id", Some("1"))],
            &[("name", Some("a"))],
            &[("name", "b")],
        );
        let saved = table.save(vec![change]).unwrap();
        assert!(
            matches!(&saved[0], SavedRow::Now(row) if row[2] == some("B") && row[3] == some("1"))
        );

        // The server refuses to set what it computes, and nothing else is saved.
        let error = table.save(vec![
            update(&[("id", Some("1"))], &[], &[("name", "c")]),
            update(&[("id", Some("2"))], &[], &[("upper", "X")]),
        ]);
        let failed = matches!(
            error,
            Err(SaveError::Failed {
                change: Some(1),
                ..
            })
        );
        assert!(failed, "{error:?}");
        assert_eq!(table.text("select name from t where id = 1"), "b");
    });
}

#[test]
fn a_change_to_what_is_already_there_is_no_conflict() {
    each("data_same", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a int, b varchar(9));
             insert into t values (1, 7, 'x')",
        );
        let row = &[("id", Some("1"))][..];
        let saved = table.save(vec![
            update(row, &[("a", Some("7"))], &[("a", "07")]),
            update(row, &[("b", Some("x"))], &[("b", "x")]),
        ]);
        let now = SavedRow::Now(vec![some("1"), some("7"), some("x")]);
        assert_eq!(saved.unwrap(), [now.clone(), now]);
    });
}

#[test]
fn shapes_are_written_as_text() {
    each("data_shapes", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, place point); insert into t values (1, null)",
        );
        let row = &[("id", Some("1"))][..];
        for (value, wanted) in [
            ("POINT(1.5 2)", "0 POINT(1.5 2)"),
            ("SRID=3857;POINT(3 4)", "3857 POINT(3 4)"),
        ] {
            table
                .save(vec![update(row, &[], &[("place", value)])])
                .unwrap();
            let sql = "select concat(st_srid(place), ' ', st_astext(place)) from t";
            assert_eq!(table.text(sql), wanted);
        }
        assert!(
            table
                .save(vec![update(row, &[], &[("place", "nowhere")])])
                .is_err()
        );
    });
}

#[test]
fn values_that_do_not_fit_are_refused_whatever_the_mode() {
    each("data_long", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a varchar(3), b tinyint, c date);
             insert into t values (1, 'x', 1, null);
             set sql_mode = '', innodb_lock_wait_timeout = 33",
        );
        for (column, value) in [("a", "abcd"), ("b", "300"), ("b", "x"), ("c", "soon")] {
            let change = update(&[("id", Some("1"))], &[], &[(column, value)]);
            assert!(table.save(vec![change]).is_err(), "{value}");
        }
        assert_eq!(table.text("select concat(a, b) from t"), "x1");
        // The session is as it was, also within a transaction.
        let settings = "select concat(@@sql_mode, @@innodb_lock_wait_timeout)";
        assert_eq!(table.text(settings), "33");
        run(&table.session, "start transaction");
        let change = update(&[("id", Some("1"))], &[], &[("a", "abcd")]);
        assert!(table.save(vec![change]).is_err());
        assert_eq!(table.text(settings), "33");
        assert_eq!(table.session.transaction(), TransactionState::Open);
    });
}

#[test]
fn conflicts_undo_everything_and_are_all_listed() {
    each("data_conflicts", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a varchar(9), b varchar(9));
             insert into t values (1, 'a', 'b'), (2, 'a', 'b'), (3, 'a', 'b'), (4, 'a', 'b'),
                 (5, 'a', 'b'), (6, 'a', 'b')",
        );
        // The names of the servers' default collations differ, but `A` is `a`
        // in both, and in one of them also `a ` with a space.
        let theirs = "update t set a = 'theirs' where id = 2; delete from t where id = 3;
             update t set b = 'theirs' where id = 4; update t set a = 'A' where id = 5;
             update t set a = 'a ' where id = 6";
        let change = |id: &str| update(&[("id", Some(id))], &[("a", Some("a"))], &[("a", "mine")]);
        let changes = || {
            vec![
                change("1"),
                change("2"),
                change("3"),
                change("4"),
                Change::Delete {
                    row: known(&[("id", Some("4"))]),
                    compared: known(&[("a", Some("a")), ("b", Some("b"))]),
                },
                change("5"),
                change("6"),
            ]
        };
        let now =
            |id: &str, a: &str, b: &str| ConflictKind::Changed(vec![some(id), some(a), some(b)]);
        let expected = [
            (1, now("2", "theirs", "b")),
            (2, ConflictKind::Gone),
            // The change to b doesn't concern whoever changes only a.
            (4, now("4", "mine", "theirs")),
            (5, now("5", "A", "b")),
            (6, now("6", "a ", "b")),
        ];
        run(&server.session, theirs);
        assert_eq!(table.conflicts(changes()), expected);
        assert_eq!(table.text("select a from t where id = 1"), "a");
    });
}

#[test]
fn a_transaction_that_sees_the_past_still_notices_changes() {
    each("data_snapshot", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a varchar(9)); insert into t values (1, 'a')",
        );
        if server.is_maria {
            // Otherwise the server refuses by itself.
            run(&table.session, "set innodb_snapshot_isolation = off");
        }
        run(&table.session, "start transaction");
        assert_eq!(table.text("select a from t"), "a");
        run(&server.session, "update t set a = 'theirs'");
        assert_eq!(table.text("select a from t"), "a");
        let change = update(&[("id", Some("1"))], &[("a", Some("a"))], &[("a", "mine")]);
        let now = ConflictKind::Changed(vec![some("1"), some("theirs")]);
        assert_eq!(table.conflicts(vec![change]), [(0, now)]);
    });
}

#[test]
fn keys_can_change() {
    each("data_keys", |server| {
        let table = Table::new(
            server,
            "create table t (`Key 1` int, `k``2` varchar(9), v varchar(9), primary key (`Key 1`, `k``2`));
             insert into t values (1, 'x', 'x'), (1, 'y', 'y')",
        );
        let row = [("Key 1", Some("1")), ("k`2", Some("y"))];
        let saved = table.save(vec![update(&row, &[], &[("Key 1", "05"), ("v", "z")])]);
        let now = SavedRow::Now(vec![some("5"), some("y"), some("z")]);
        assert_eq!(saved.unwrap(), [now]);
        // The same key to the server, but not to the user.
        let row = [("Key 1", Some("5")), ("k`2", Some("y"))];
        let saved = table.save(vec![update(&row, &row, &[("k`2", "Y")])]);
        let now = SavedRow::Now(vec![some("5"), some("Y"), some("z")]);
        assert_eq!(saved.unwrap(), [now]);
        let change = Change::Delete {
            row: known(&row),
            compared: known(&row),
        };
        let now = ConflictKind::Changed(vec![some("5"), some("Y"), some("z")]);
        assert_eq!(table.conflicts(vec![change]), [(0, now)]);
        // Taken already.
        let row = [("Key 1", Some("5")), ("k`2", Some("Y"))];
        let error = table.save(vec![update(&row, &[], &[("Key 1", "1"), ("k`2", "x")])]);
        assert!(error.unwrap_err().to_string().contains("Duplicate entry"));
    });
}

#[test]
fn a_key_made_by_the_server_is_not_guessed() {
    each("data_guess", |server| {
        let table = Table::new(
            server,
            "create table t (id varchar(36) default (uuid()) primary key, a int)",
        );
        let saved = table.save(vec![
            insert(&[("a", "1")]),
            insert(&[("id", "x"), ("a", "2")]),
        ]);
        let now = SavedRow::Now(vec![some("x"), some("2")]);
        assert_eq!(saved.unwrap(), [SavedRow::Hidden, now]);
        assert_eq!(table.text("select count(*) from t"), "2");
    });
}

#[test]
fn rows_without_a_key_are_only_shown() {
    each("data_keyless", |server| {
        let table = Table::new(server, "create table t (a int, b int, unique (a))");
        assert!(table.target().unwrap_err().contains("no primary key"));
    });
}

#[test]
fn what_cannot_be_undone_is_saved_row_by_row() {
    each("data_final", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a int) engine = MyISAM;
             insert into t values (1, 1), (2, 2)",
        );
        let change = |id: &str| update(&[("id", Some(id))], &[("a", Some(id))], &[("a", "9")]);
        let error = table.save(vec![change("1"), change("2")]).unwrap_err();
        assert!(error.to_string().contains("only one row"));
        assert_eq!(table.text("select sum(a) from t"), "3");
        table.save(vec![change("1")]).unwrap();
        assert_eq!(table.text("select sum(a) from t"), "11");
    });
}

#[test]
fn saving_joins_or_starts_a_transaction() {
    each("data_transaction", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a varchar(9)); insert into t values (1, 'x')",
        );
        let change = |from, to| update(&[("id", Some("1"))], &[("a", Some(from))], &[("a", to)]);
        run(&table.session, "start transaction");
        table.save(vec![change("x", "y")]).unwrap();
        // A conflict takes back only itself.
        table.conflicts(vec![change("x", "z")]);
        assert_eq!(table.text("select a from t"), "y");
        run(&table.session, "rollback");
        assert_eq!(table.text("select a from t"), "x");

        let begin = Some("start transaction".to_owned());
        let by_hand = |from, to| table.save_with(vec![change(from, to)], None, begin.clone());
        // If nothing is saved, nothing is left open.
        assert!(by_hand("other", "y").is_err());
        assert_eq!(table.session.transaction(), TransactionState::None);
        by_hand("x", "y").unwrap();
        by_hand("y", "z").unwrap();
        assert_eq!(table.session.transaction(), TransactionState::Open);
        run(&table.session, "rollback");
        assert_eq!(table.text("select a from t"), "x");
    });
}

#[test]
fn other_settings_for_text_are_noticed() {
    each("data_settings", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a timestamp null);
             insert into t values (1, '2026-01-01')",
        );
        let settings = block_on(text_settings(&table.session)).unwrap();
        let change = || update(&[("id", Some("1"))], &[], &[("a", "2026-01-02 00:00:00")]);
        run(&table.session, "set time_zone = '+05:00'");
        let error = table.save_with(vec![change()], Some(settings.clone()), None);
        assert!(error.unwrap_err().to_string().contains("settings"));
        run(&table.session, "set time_zone = default");
        table
            .save_with(vec![change()], Some(settings), None)
            .unwrap();
    });
}

#[test]
fn filters_sorts_and_groups() {
    each("data_filters", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a varchar(20), n decimal(9,2), f float);
             insert into t values (1, 'Žluť 50%', 1.5, 0.1), (2, 'a_b\\\\c', 2, 0.2),
                 (3, null, null, null), (4, 'aXb', 10, 1)",
        );
        let find = |column: &str, operator, value: &str| {
            let mut query = table.query();
            query.filter.conditions = vec![Condition::new(column, operator, value)];
            query.sort = vec![Sort {
                column: "id".into(),
                descending: true,
            }];
            let rows = table.rows(&query).into_iter();
            rows.map(|row| row[0].clone().unwrap().text)
                .collect::<String>()
        };
        use Operator::*;
        for (column, operator, value, expected) in [
            ("a", Contains, "50%", "1"),
            ("a", Contains, "a_b", "2"),
            ("a", Contains, "\\", "2"),
            ("a", ContainsNot, "x", "321"),
            ("a", StartsWith, "ž", "1"),
            ("a", EndsWith, "B", "4"),
            ("a", Matches, "^A.b", "42"),
            ("a", Matches, "b\\\\c", "2"),
            ("a", IsNull, "", "3"),
            ("a", In, "axb, 'nothing'", "4"),
            ("n", Matches, "\\.50$", "1"),
            ("n", Between, "1.5 .. 2", "21"),
            ("n", NotIn, "10, 2", "31"),
            ("f", Is, "0.1", "1"),
            ("f", Greater, "0.1", "42"),
        ] {
            assert_eq!(
                find(column, operator, value),
                expected,
                "{column} {operator:?} {value}"
            );
        }
        // The server would look for 0.
        let mut query = table.query();
        query.filter.conditions = vec![Condition::new("id", Is, "x")];
        let error = query.select(table.connection.dialect()).unwrap_err();
        assert!(error.contains("isn't a number"));

        let grouping = Grouping {
            by: vec!["a".into()],
            aggregates: vec![
                Aggregate {
                    function: Function::Sum,
                    column: "n".into(),
                },
                Aggregate {
                    function: Function::Distinct,
                    column: "f".into(),
                },
            ],
        };
        let sql = table.query().group(&grouping, table.connection.dialect());
        assert_eq!(table.all(&sql.unwrap()).len(), 4);
    });
}

#[test]
fn long_values_are_cut_and_marked() {
    each("data_cut", |server| {
        let table = Table::new(
            server,
            "create table t (id int primary key, a longtext, b longblob, c json, d varchar(9));
             insert into t values (1, repeat('é', 5000), repeat('b', 5000),
                 json_quote(repeat('j', 5000)), 'd'), (2, 'é', 'b', '[]', 'd')",
        );
        let mut query = table.query();
        query.cut_after = Some(4096);
        let rows = table.rows(&query);
        assert_eq!(rows[0][5], some("01110"));
        assert_eq!(rows[0][1], Some("é".repeat(1000).into()));
        assert_eq!(rows[0][2], Some(format!("0x{}", "62".repeat(1000)).into()));
        assert_eq!(rows[0][3].as_ref().unwrap().len(), 1000);
        assert_eq!(
            rows[1][1..],
            [
                some("é"),
                some("0x62"),
                some("[]"),
                some("d"),
                some("00000")
            ]
        );
    });
}

#[test]
fn a_huge_table_shows_its_first_rows_at_once() {
    each("data_huge", |server| {
        let table = Table::new(
            server,
            &format!(
                "create table t (id int primary key, a varchar(20), key (a));
                 insert into t select a, concat('row ', a) from ({}) s",
                series(100_000)
            ),
        );
        let mut query = table.query();
        for column in [None, Some("id"), Some("a")] {
            query.sort = column
                .map(|column| Sort {
                    column: column.into(),
                    descending: true,
                })
                .into_iter()
                .collect();
            query.index = table.details().index_for(&query.sort);
            let sql = query.select(table.connection.dialect()).unwrap();
            let start = std::time::Instant::now();
            let query = table.session.execute(&sql, 100);
            assert_eq!(super::until_paused(&query), 100);
            eprintln!("first page by {column:?}: {:?}", start.elapsed());
            drop(query);
            let plan = table.all(&format!("explain {sql}"));
            let sorts = plan[0]
                .iter()
                .flatten()
                .any(|cell| cell.contains("filesort"));
            assert!(!sorts, "{column:?}");
        }
    });
}
