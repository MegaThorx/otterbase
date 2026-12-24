//! Files into tables and back, on servers that take rows in bulk and on those
//! that don't.

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use otterbase_core::{
    Connection, Session,
    catalog::ObjectName,
    transfer::{
        BadRow, ColumnPlan, Commit, Compression, CsvOptions, ErrorKind, ExcelOptions, Export,
        ExportFormat, Generate, Generator, IfExists, Import, ImportMode, Imported, InsertOptions,
        JobError, JsonOptions, JsonShape, Mapping, NewColumn, NewTable, OnError, Running, Source,
        Target, ValueOptions, guess, read::detect, tidy_name,
    },
};

use crate::{
    common::{block_on, fetch, run},
    server::{Server, cell, each, each_and_bulk},
};

/// Every column of the file goes to the column of the same name.
fn job(file: &Path, table: ObjectName, columns: &[&str]) -> Import {
    let mapping = |name: &&str| Mapping {
        from: (*name).into(),
        to: (*name).into(),
    };
    Import {
        file: file.into(),
        format: detect(file).unwrap(),
        values: ValueOptions::default(),
        table,
        create: None,
        columns: columns.iter().map(mapping).collect(),
        mode: ImportMode::Insert,
        truncate: false,
        commit: Commit::AtEnd,
        on_error: OnError::Stop,
    }
}

fn start(job: &Import, connection: &Connection) -> Result<Imported, JobError> {
    job.clone().start(connection.clone()).result_blocking()
}

fn rows(session: &Session, sql: &str) -> Vec<Vec<Option<String>>> {
    let rows = fetch(session, sql).unwrap_or_else(|error| panic!("{error}\n{sql}"));
    let columns = rows.columns().len();
    let row = |row: otterbase_core::Row| (0..columns).map(|ix| row.string(ix)).collect();
    rows.iter().map(row).collect()
}

/// Each row in one line.
fn lines(session: &Session, sql: &str) -> Vec<String> {
    let row = |row: Vec<Option<String>>| {
        let cells = row.into_iter();
        let cells: Vec<_> = cells.map(|cell| cell.unwrap_or("NULL".into())).collect();
        cells.join("|")
    };
    rows(session, sql).into_iter().map(row).collect()
}

fn names(server: &Server, table: &str) -> ObjectName {
    ObjectName::new(cell(&server.session, "select database()"), table)
}

const COLUMNS: [&str; 19] = [
    "id", "t", "c", "n", "price", "f", "b", "d", "ts", "tz", "ti", "y", "doc", "raw", "bits",
    "mood", "tags", "big", "place",
];

const HOSTILE: &[&str] = &[
    "",
    " ",
    " padded ",
    "NULL",
    "\\N",
    "\\",
    "\\\\t",
    "\"",
    "'",
    "a,b;c\td|e",
    "line\nbreak",
    "windows\r\nbreak",
    "\r",
    "007",
    "=1+1",
    "true",
    "2025-12-24",
    "<a>&amp;</a>",
    "{\"a\": 1}",
    "'; drop table t; -- ",
    "é ß 🦦 \u{202e}\u{feff}x",
    "\u{1}\u{8}\u{b}\u{c}\u{1f}\u{7f}",
    "#N/A",
    "%_",
];

#[test]
fn hostile_values_survive_every_format() {
    each_and_bulk("round", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        run(
            session,
            "create table a (id int primary key, t text, c varchar(200), n decimal(40, 12), \
             price decimal(30,2), f double, b tinyint(1), d date, ts datetime(6), \
             tz timestamp(6) null, ti time(3), y year, doc json, raw varbinary(20), bits bit(12), \
             mood enum('ok', 'so, so'), tags set('a', 'b'), big bigint unsigned, place point) \
             default charset utf8mb4",
        );
        for (ix, text) in HOSTILE.iter().enumerate() {
            let text = session.driver().dialect().quote_literal(text);
            run(
                session,
                &format!(
                    "insert into a (id, t, c, doc) \
                     values ({ix}, {text}, {text}, json_object('k', {text}))"
                ),
            );
        }
        run(
            session,
            "insert into a (id) values (100); \
             insert into a values (101, 'x', 'y', 1234567890123456789012345678.123456789012, \
             1234567890123456789012345678.10, 0.30000000000000004, true, '2025-12-24', \
             '2025-12-24 01:02:03.123456', '2025-12-24 01:02:03.5', '-838:59:59', 2025, \
             '[1, 1.5, null, {\"a\": []}]', x'00ff0a', b'101', 'so, so', 'a,b', \
             18446744073709551615, st_geomfromtext('point(1 2)')), \
             (102, 'x', 'y', -0.5, -0.05, 1e300, false, '1000-01-01', '9999-12-31 23:59:59', \
             '1970-01-02 00:00:00', '00:00:01.5', 1901, '\"text\"', '', b'0', 'ok', '', 0, null)",
        );
        let all = "select * from a order by id";
        // MariaDB keeps JSON as it was written.
        let rows = |session: &Session, sql: &str| {
            let mut rows = rows(session, sql);
            for row in &mut rows {
                for cell in row
                    .iter_mut()
                    .flatten()
                    .filter(|cell| cell.starts_with(['{', '[']))
                {
                    cell.retain(|c| c != ' ');
                }
            }
            rows
        };
        let wanted = rows(session, all);
        let folder = tempfile::tempdir().unwrap();
        let csv = CsvOptions::default();
        let json = |shape| {
            ExportFormat::Json(JsonOptions {
                shape,
                without_names: false,
            })
        };
        let other = CsvOptions {
            delimiter: ';',
            null: "NULL".into(),
            crlf: true,
            bom: true,
            ..csv.clone()
        };
        for (name, format) in [
            ("plain.csv", ExportFormat::Csv(csv)),
            ("other.csv.gz", ExportFormat::Csv(other)),
            ("array.json", json(JsonShape::Array)),
            ("lines.jsonl", json(JsonShape::Lines)),
            ("book.xlsx", ExportFormat::Excel(ExcelOptions::default())),
        ] {
            let path = folder.path().join(name);
            let export = Export {
                sources: vec![Source::table(names(server, "a"))],
                format,
                compression: Compression::of(&path),
                target: Target::File(path.clone()),
                if_exists: IfExists::Fail,
            };
            export.start(connection.clone()).result_blocking().unwrap();
            // Without the last column, much of it can go in bulk.
            run(session, "drop table if exists b; create table b like a");
            let done = start(&job(&path, names(server, "b"), &COLUMNS), &connection);
            let done = done.unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(done.written, wanted.len() as u64, "{name}");
            let found = rows(session, "select * from b order by id");
            for (found, wanted) in found.iter().zip(&wanted) {
                for ((found, wanted), column) in found.iter().zip(wanted).zip(COLUMNS) {
                    assert_eq!(found, wanted, "{name}: {column} of {:?}", wanted);
                }
            }
            run(session, "truncate b");
            let plain = [
                "id", "t", "c", "n", "price", "f", "b", "d", "ts", "ti", "y", "doc", "mood",
                "tags", "big",
            ];
            let done = start(&job(&path, names(server, "b"), &plain), &connection);
            done.unwrap_or_else(|error| panic!("{name}: {error}"));
            let of = |table: &str| format!("select {} from {table} order by id", plain.join(", "));
            assert_eq!(rows(session, &of("b")), rows(session, &of("a")), "{name}");
        }

        // SQL runs by itself.
        let path = folder.path().join("a.sql");
        let export = Export {
            sources: vec![Source::table(names(server, "a"))],
            format: ExportFormat::Sql(InsertOptions::default()),
            compression: Compression::None,
            target: Target::File(path.clone()),
            if_exists: IfExists::Fail,
        };
        export.start(connection.clone()).result_blocking().unwrap();
        run(session, "truncate a");
        run(session, &fs::read_to_string(path).unwrap());
        assert_eq!(rows(session, all), wanted);
    });
}

#[test]
fn bad_rows_are_named_and_kept() {
    each_and_bulk("bad", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        run(
            session,
            "create table p (id int primary key); insert into p values (1); \
             create table t (id int primary key, name varchar(5) not null, \
             n int check (n > 0), p int, foreign key (p) references p (id))",
        );
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.csv");
        let mut text = String::from("id,name,n,p\n");
        for id in 1..=2000 {
            text.push_str(&match id {
                10 => "10,\"two\nlines\",1,1\n".into(),
                20 => "x20,a,1,1\n".into(),
                30 => "30,,1,1\n".into(),
                40 => "40,a,-1,1\n".into(),
                50 => "50,a,1,99\n".into(),
                60 => "1,a,1,1\n".into(),
                70 => "70,too long,1,1\n".into(),
                80 => "80,a\n".into(),
                id => format!("{id},a,1,1\n"),
            });
        }
        fs::write(&path, text).unwrap();
        let columns = ["id", "name", "n", "p"];
        let mut import = job(&path, names(server, "t"), &columns);
        import.values.empty_is_null = true;
        let count = || cell(session, "select count(*) from t");
        let error = start(&import, &connection).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Data);
        assert!(error.message.starts_with("Line 11: "), "{error}");
        assert!(error.message.contains("column 'name'"), "{error}");
        assert_eq!(count(), "0");

        let rejects = folder.path().join("bad.csv");
        import.on_error = OnError::Skip {
            limit: None,
            rejects: Some(rejects.clone()),
        };
        for commit in [Commit::AtEnd, Commit::EachBatch] {
            import.commit = commit;
            import.truncate = true;
            let done = start(&import, &connection).unwrap();
            assert_eq!((done.read, done.written, done.bad), (2000, 1992, 8));
            assert_eq!(count(), "1992");
            let mut bad: Vec<_> = done.examples.iter().map(|bad| bad.line).collect();
            bad.sort_unstable();
            assert_eq!(bad, [11, 22, 32, 42, 52, 62, 72, 82]);
            let reason = |line| {
                let bad: &BadRow = done.examples.iter().find(|bad| bad.line == line).unwrap();
                bad.reason.clone()
            };
            assert_eq!(reason(22), "id: “x20” isn't a number.");
            assert!(reason(32).contains("'name'"), "{}", reason(32));
            assert!(
                reason(42).to_lowercase().contains("constraint"),
                "{}",
                reason(42)
            );
            assert!(reason(52).contains("foreign key"), "{}", reason(52));
            assert!(reason(62).contains("Duplicate entry"), "{}", reason(62));
            assert_eq!(reason(82), "It has 2 values instead of 4.");
            let text = fs::read_to_string(&rejects).unwrap();
            assert!(text.starts_with("line,problem,id,name,n,p\n"));
        }

        // Too many bad rows take everything back, even the emptying.
        import.commit = Commit::AtEnd;
        import.on_error = OnError::Skip {
            limit: Some(3),
            rejects: None,
        };
        let error = start(&import, &connection).unwrap_err();
        let expected = "More than 3 rows don't fit.";
        assert!(error.message.starts_with(expected), "{error}");
        assert_eq!(count(), "1992");

        import.table = names(server, "missing");
        let error = start(&import, &connection).unwrap_err();
        assert!(error.message.contains("doesn't exist"), "{error}");
    });
}

#[test]
fn values_that_only_nearly_fit_are_refused() {
    each_and_bulk("nearly", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        // Whatever the user's sessions allow.
        run(
            session,
            "create table t (id int, small tinyint, word varchar(3), day date, \
             mood enum('a', 'b'))",
        );
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.csv");
        for (values, column) in [
            ("1,2,abcd,2025-01-01,a", "word"),
            ("1,2,abc,2025-02-30,a", "day"),
            ("1,2,abc,2025-01-01,c", "mood"),
            ("1,300,abc,2025-01-01,a", "small"),
        ] {
            let text = format!("id,small,word,day,mood\n0,0,x,2025-01-01,b\n{values}\n");
            fs::write(&path, text).unwrap();
            let columns = ["id", "small", "word", "day", "mood"];
            let error = start(&job(&path, names(server, "t"), &columns), &connection);
            let error = error.unwrap_err();
            assert!(error.message.starts_with("Line 3: "), "{values}: {error}");
            assert!(error.message.contains(column), "{values}: {error}");
            assert_eq!(cell(session, "select count(*) from t"), "0");
        }
    });
}

#[test]
fn rows_that_are_there_already() {
    each_and_bulk("merge", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        run(
            session,
            "create table t (id int auto_increment primary key, a varchar(20), \
             b varchar(9) default 'kept', code int unique); \
             insert into t (a, b, code) values ('old 1', 'x', 1), ('old 2', 'x', 2)",
        );
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.csv");
        fs::write(&path, "id,a\n2,new 2\n3,first 3\n3,last 3\n").unwrap();
        let mut import = job(&path, names(server, "t"), &["id", "a"]);
        let table = "select id, a, b from t order by 1";
        let error = start(&import, &connection).unwrap_err();
        assert!(error.message.contains("Duplicate entry"), "{error}");

        import.mode = ImportMode::Skip;
        let done = start(&import, &connection).unwrap();
        assert_eq!((done.written, done.skipped), (1, 2));
        assert_eq!(
            lines(session, table),
            ["1|old 1|x", "2|old 2|x", "3|first 3|kept"]
        );

        import.mode = ImportMode::Update {
            key: vec!["id".into()],
        };
        let done = start(&import, &connection).unwrap();
        assert_eq!((done.written, done.skipped), (3, 0));
        let wanted = ["1|old 1|x", "2|new 2|x", "3|last 3|kept"];
        assert_eq!(lines(session, table), wanted);

        // A clash in another key is no reason to change that row.
        fs::write(&path, "id,a,code\n7,seven,1\n").unwrap();
        import.columns = job(&path, names(server, "t"), &["id", "a", "code"]).columns;
        let error = start(&import, &connection).unwrap_err();
        assert!(error.message.contains("Duplicate entry"), "{error}");
        assert_eq!(lines(session, table), wanted);
        fs::write(&path, "id,a,code\n7,seven,7\n1,one,1\n").unwrap();
        assert_eq!(start(&import, &connection).unwrap().written, 2);
        assert_eq!(
            lines(session, table),
            ["1|one|x", "2|new 2|x", "3|last 3|kept", "7|seven|kept"]
        );

        // Nothing but a unique key can say which row it is.
        import.mode = ImportMode::Update {
            key: vec!["a".into()],
        };
        let error = start(&import, &connection).unwrap_err();
        assert!(error.message.contains("unique index"), "{error}");
    });
}

#[test]
fn tables_that_take_nothing_back() {
    each_and_bulk("final", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        run(
            session,
            "create table t (id int primary key, a varchar(3)) engine = myisam; \
             insert into t values (3, 'old')",
        );
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.csv");
        fs::write(&path, "id,a\n1,a\n2,long\n3,c\n4,d\n").unwrap();
        let mut import = job(&path, names(server, "t"), &["id", "a"]);
        import.on_error = OnError::Skip {
            limit: None,
            rejects: None,
        };
        let done = start(&import, &connection).unwrap();
        assert_eq!((done.written, done.bad), (2, 2));
        assert_eq!(
            lines(session, "select * from t order by id"),
            ["1|a", "3|old", "4|d"]
        );
        // The rows before the bad one stay, and the message says so.
        run(session, "delete from t");
        import.on_error = OnError::Stop;
        let error = start(&import, &connection).unwrap_err();
        assert_eq!(cell(session, "select count(*) from t"), "1");
        assert!(error.message.contains("Line 3"), "{error}");
        assert!(error.message.contains("1 row"), "{error}");
    });
}

#[test]
fn new_tables() {
    each_and_bulk("new", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.csv");
        fs::write(
            &path,
            "Name;Preis;Datum;Aktiv;Zeit;Doc;Uhr\n\
             Otter;1.234,50;24.12.2025;true;2025-12-24 10:00:00+02:00;{};10:15\n\
             Biber;x;1.1.2026;false;2025-12-24 10:00:00+02:00;[];11:15\n",
        )
        .unwrap();
        let mut import = job(&path, names(server, "t"), &[]);
        let (file, format) = (path.clone(), import.format.clone());
        let guessed = Running::start(move |control| guess(&file, &format, 1, control));
        let guessed = guessed.result_blocking().unwrap();
        import.values = guessed.values;
        let dialect = connection.dialect();
        let mut new = NewTable::default();
        for column in guessed.columns {
            let name = tidy_name(&column.name);
            import.columns.push(Mapping {
                from: column.name,
                to: name.clone(),
            });
            new.columns.push(NewColumn {
                name,
                type_name: dialect.type_for(column.kind).into(),
            });
        }
        import.create = Some(new);
        let error = start(&import, &connection).unwrap_err();
        assert!(
            error
                .message
                .starts_with("Line 3: preis: “x” isn't a number."),
            "{error}"
        );
        assert!(error.message.contains("is there already"), "{error}");
        assert_eq!(cell(session, "select count(*) from t"), "0");
        run(session, "drop table t");
        import.on_error = OnError::Skip {
            limit: None,
            rejects: None,
        };
        start(&import, &connection).unwrap();
        assert_eq!(
            lines(
                session,
                "select name, preis, datum, aktiv, zeit, doc, uhr from t"
            ),
            ["Otter|1234.5000000000|2025-12-24|1|2025-12-24 08:00:00.000000|{}|10:15:00.000000"]
        );
    });
}

#[test]
fn cancelling_and_read_only_connections_change_nothing() {
    each_and_bulk("stop", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        run(
            session,
            "create table t (id int); insert into t values (-1)",
        );
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.csv");
        let ids = (0..600_000).map(|id| format!("{id}\n"));
        fs::write(&path, format!("id\n{}", ids.collect::<String>())).unwrap();
        let mut import = job(&path, names(server, "t"), &["id"]);
        import.truncate = true;
        let mut running = import.clone().start(connection.clone());
        while block_on(running.progress()).unwrap().rows == 0 {}
        running.cancel();
        let error = running.result_blocking().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        // The server may still be busy taking it back.
        let started = Instant::now();
        while cell(session, "select count(*) from t") != "1" {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(50));
        }

        let reader = server.open(|profile| profile.params.read_only = true);
        import.truncate = false;
        let error = start(&import, &reader).unwrap_err();
        assert!(error.message.to_lowercase().contains("read"), "{error}");
        assert_eq!(cell(session, "select count(*) from t"), "1");
    });
}

#[test]
fn sql_that_creates_its_tables() {
    each("define", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        let twice = "twice int generated always as (b * 2) stored";
        run(
            session,
            &format!(
                "create table unused (id int); \
                 create table b (id int auto_increment primary key, name varchar(9) unique); \
                 create table a (id int auto_increment primary key, b int, \
                 mood enum('ok', 'sad') default 'ok', {twice}, foreign key (b) references b (id)); \
                 insert into b (name) values ('x'), ('y'); insert into a (b) values (2), (1)"
            ),
        );
        run(
            session,
            "create trigger refuse before insert on a for each row \
             begin if new.b = 1 then signal sqlstate '45000' set message_text = 'no'; end if; end",
        );
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.sql");
        let export = Export {
            // The first one refers to the second.
            sources: vec![
                Source::table(names(server, "a")),
                Source::table(names(server, "b")),
            ],
            format: ExportFormat::Sql(InsertOptions {
                definitions: true,
                ..InsertOptions::default()
            }),
            compression: Compression::None,
            target: Target::File(path.clone()),
            if_exists: IfExists::Fail,
        };
        export.start(connection.clone()).result_blocking().unwrap();
        let text = fs::read_to_string(path).unwrap();
        assert!(!text.contains("unused"), "{text}");
        run(session, "drop table a, b");
        run(session, &text);
        assert_eq!(
            lines(session, "select id, b, mood, twice from a order by id"),
            ["1|2|ok|4", "2|1|ok|2"],
            "{text}"
        );
        run(
            session,
            "insert into b (name) values ('z'); insert into a (b) values (3)",
        );
        assert_eq!(cell(session, "select max(id) from a"), "3");
        let refused = fetch(session, "insert into a (b) values (1)");
        assert!(refused.is_err(), "the trigger is there: {text}");
    });
}

fn plan<'a>(job: &'a mut Generate, column: &str) -> &'a mut ColumnPlan {
    let mut plans = job.columns.iter_mut();
    plans.find(|plan| plan.column == column).unwrap()
}

#[test]
fn made_up_rows() {
    each_and_bulk("generate", |server| {
        let (session, connection) = (&server.session, server.open(|_| {}));
        run(
            session,
            "create table customers (id int primary key, first_name varchar(30) not null, \
             email varchar(40) unique not null, country char(2), active boolean, \
             rating smallint check (rating between 1 and 5), mood enum('happy', 'sad'), \
             flags set('a', 'b'), born date, tier varchar(9) check (tier in ('gold', 'silver')), \
             meta json, hash varbinary(16), born_in year, bits bit(3), at time, big bigint unsigned, \
             place point); \
             create table products (sku varchar(12) primary key, name text, \
             price decimal(6,2) not null check (price > 0), slot int unique check (slot > 10), \
             made timestamp default current_timestamp, \
             twice decimal(8,2) generated always as (price * 2) stored); \
             create table orders (id bigint auto_increment primary key, customer_id int not null, \
             parent bigint, foreign key (customer_id) references customers (id), \
             foreign key (parent) references orders (id)); \
             create table lines_ (order_id bigint, sku varchar(12), quantity int not null, \
             primary key (order_id, sku), foreign key (order_id) references orders (id), \
             foreign key (sku) references products (sku))",
        );
        let propose = |table: &str, rows| {
            let (connection, table) = (connection.clone(), names(server, table));
            let job = Running::start(move |control| {
                Generate::propose(&connection, &table, rows, control)
            });
            job.result_blocking().unwrap().0
        };
        for (table, rows) in [
            ("customers", 3000),
            ("products", 200),
            ("orders", 5000),
            ("lines_", 20_000),
        ] {
            let job = propose(table, rows);
            let written = job.clone().start(connection.clone()).result_blocking();
            let written = written.unwrap_or_else(|e| panic!("{table}: {e}\n{job:#?}"));
            assert_eq!(written, rows);
            let count = cell(session, &format!("select count(*) from {table}"));
            assert_eq!(count, rows.to_string());
        }
        let mut more = propose("customers", 10);
        plan(&mut more, "email").generator = Generator::Pattern("[a-z]{12}".into());
        more.start(connection.clone()).result_blocking().unwrap();

        // Nothing is lost if there aren't enough values.
        run(
            session,
            "create table few (digit int unique); insert into few values (99)",
        );
        let mut few = propose("few", 50);
        few.truncate = true;
        plan(&mut few, "digit").generator = Generator::Pattern("[0-9]".into());
        plan(&mut few, "digit").nulls = 0;
        let error = few.start(connection.clone()).result_blocking().unwrap_err();
        assert!(error.message.contains("after 10 rows"), "{error}");
        assert_eq!(cell(session, "select digit from few"), "99");
    });
}
