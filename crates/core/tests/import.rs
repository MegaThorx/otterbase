//! Whole imports from real files.

mod common;

use std::{fs, path::Path};

use common::{block_on, fetch, open, run};
use otterbase_core::{
    Connection, Session,
    catalog::ObjectName,
    transfer::{
        BadRow, Commit, Compression, CsvOptions, ErrorKind, ExcelOptions, Export, ExportFormat,
        IfExists, Import, ImportMode, Imported, InsertOptions, JobError, JsonOptions, JsonShape,
        Mapping, NewColumn, NewTable, OnError, Running, Source, Target, ValueOptions, guess,
        read::detect, tidy_name,
    },
};

fn session(connection: &Connection) -> Session {
    connection.open_session().recv_blocking().unwrap().unwrap()
}

/// Every column of the file goes to the column of the same name.
fn job(file: &Path, table: &str, columns: &[&str]) -> Import {
    let (schema, name) = table.split_once('.').unwrap();
    let mapping = |name: &&str| Mapping {
        from: (*name).into(),
        to: (*name).into(),
    };
    Import {
        file: file.into(),
        format: detect(file).unwrap(),
        values: ValueOptions::default(),
        table: ObjectName::new(schema, name),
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
    let rows = fetch(session, sql).unwrap();
    let columns = rows.columns().len();
    let row = |row: otterbase_core::Row| (0..columns).map(|ix| row.string(ix)).collect();
    rows.iter().map(row).collect()
}

fn count(session: &Session, table: &str) -> String {
    let rows = rows(session, &format!("select count(*) from {table}"));
    rows[0][0].clone().unwrap()
}

const COLUMNS: [&str; 16] = [
    "id", "t", "c", "n", "price", "f", "b", "d", "ts", "tz", "doc", "tags", "raw", "u", "i", "r",
];

/// Text that has broken some format before.
const HOSTILE: &[&str] = &[
    "",
    " ",
    " padded ",
    "NULL",
    "null",
    "\\N",
    "\\.",
    "\\",
    "\"",
    "\"\"",
    "a,b;c\td|e",
    "line\nbreak",
    "windows\r\nbreak",
    "\r",
    "007",
    "1e5",
    "=1+1",
    "+49 123",
    "-",
    "true",
    "2025-12-24",
    "_x000D_",
    "_x005F_",
    "<a>&amp;</a>",
    "]]>",
    "{\"a\": 1}",
    "[1]",
    "{1,NULL}",
    "'; drop table t; --",
    "$$ $1 E'\\''",
    "é ß 🦦 \u{202e}\u{feff}x",
    "\u{1}\u{8}\u{b}\u{c}\u{1f}\u{7f}",
    "\u{fffd}\u{fffe}",
    "#N/A",
];

#[test]
fn hostile_values_survive_every_format() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists transfer_round cascade; create schema transfer_round; \
         create table transfer_round.a (id int primary key, t text, c varchar(200), n numeric, \
         price numeric(30,2), f float8, b bool, d date, ts timestamp, tz timestamptz, doc jsonb, \
         tags text[], raw bytea, u uuid, i interval, r int4range)",
    );
    for (ix, text) in HOSTILE.iter().enumerate() {
        let text = session.driver().dialect().quote_literal(text);
        run(
            &session,
            &format!(
                "insert into transfer_round.a (id, t, c, doc, tags) values ({ix}, {text}, {text}, \
                 jsonb_build_object('k', replace({text}, chr(1), '')), array[{text}, null, 'NULL'])"
            ),
        );
    }
    run(
        &session,
        "insert into transfer_round.a values \
         (100, null, null, null, null, null, null, null, null, null, null, null, null, null, null, null), \
         (101, 'x', 'y', 123456789012345678901234567890.123456789, 12345678901234567890.10, \
          0.1::float8 + 0.2, true, '2025-12-24', '2025-12-24 01:02:03.123456', \
          '2025-12-24 01:02:03.5+05:30', '[1, 1.10, 12345678901234567890, null, {\"a\": []}]', \
          '{}', '\\x00ff0a', '0b0e3d1c-6a53-4c39-9d5e-2f1f6a1b2c3d', '1 year 2 days 03:04:05.6', '[1,5)'), \
         (102, 'x', 'y', 'NaN', -0.05, 'Infinity', false, '0044-03-15 BC', 'infinity', \
          '1900-01-01 00:00:00+00', '\"text\"', '{{a,b},{c,\"d e\"}}', '', null, '-1 day', 'empty'), \
         (103, 'x', 'y', 0.000000000000000001, 1.50, 1e300, false, '1899-12-31', \
          '2025-12-24 00:00:00', '9999-12-31 23:59:59+00', '{}', null, null, null, '0', '(,)'), \
         (104, 'x', 'y', 1000, 0, -0.0, true, '9999-12-31', '2025-06-01 12:00:00.25', null, \
          'true', '{1}', null, null, null, null)",
    );
    let wanted = rows(&session, "select * from transfer_round.a order by id");
    let folder = tempfile::tempdir().unwrap();
    let csv = CsvOptions::default();
    let with_names = |shape| {
        ExportFormat::Json(JsonOptions {
            shape,
            without_names: false,
        })
    };
    let formats = [
        ("plain.csv", ExportFormat::Csv(csv.clone())),
        (
            "other.csv.gz",
            ExportFormat::Csv(CsvOptions {
                delimiter: ';',
                null: "NULL".into(),
                crlf: true,
                bom: true,
                ..csv.clone()
            }),
        ),
        (
            "quoted.tsv.zst",
            ExportFormat::Csv(CsvOptions {
                delimiter: '\t',
                quote_all: true,
                ..csv
            }),
        ),
        ("array.json", with_names(JsonShape::Array)),
        ("lines.jsonl", with_names(JsonShape::Lines)),
        ("book.xlsx", ExportFormat::Excel(ExcelOptions::default())),
    ];
    for (name, format) in formats {
        let path = folder.path().join(name);
        let export = Export {
            sources: vec![Source::table(ObjectName::new("transfer_round", "a"))],
            format,
            compression: Compression::of(&path),
            target: Target::File(path.clone()),
            if_exists: IfExists::Fail,
        };
        export.start(connection.clone()).result_blocking().unwrap();
        run(
            &session,
            "drop table if exists transfer_round.b; \
             create table transfer_round.b (like transfer_round.a including all)",
        );
        let import = job(&path, "transfer_round.b", &COLUMNS);
        let done = start(&import, &connection).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(done.written, wanted.len() as u64, "{name}");
        let found = rows(&session, "select * from transfer_round.b order by id");
        for (found, wanted) in found.iter().zip(&wanted) {
            for ((found, wanted), column) in found.iter().zip(wanted).zip(COLUMNS) {
                assert_eq!(found, wanted, "{name}: {column} of {:?}", wanted);
            }
        }
    }

    // SQL runs by itself.
    let path = folder.path().join("a.sql");
    let export = Export {
        sources: vec![Source::table(ObjectName::new("transfer_round", "a"))],
        format: ExportFormat::Sql(InsertOptions::default()),
        compression: Compression::None,
        target: Target::File(path.clone()),
        if_exists: IfExists::Fail,
    };
    export.start(connection.clone()).result_blocking().unwrap();
    run(&session, "truncate transfer_round.a");
    run(&session, &fs::read_to_string(path).unwrap());
    let found = rows(&session, "select * from transfer_round.a order by id");
    assert_eq!(found, wanted);
    run(&session, "drop schema transfer_round cascade");
}

#[test]
fn bad_rows_are_named_and_kept() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists transfer_bad cascade; create schema transfer_bad; \
         create table transfer_bad.p (id int primary key); insert into transfer_bad.p values (1); \
         create table transfer_bad.t (id int primary key, name varchar(5) not null, \
         n int check (n > 0), p int references transfer_bad.p)",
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
    let mut import = job(&path, "transfer_bad.t", &columns);
    let error = start(&import, &connection).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Data);
    let expected = "Line 11: ERROR: value too long for type character varying(5) (22001)";
    assert!(error.message.starts_with(expected), "{error}");
    assert_eq!(count(&session, "transfer_bad.t"), "0");

    // The others go in, in one transaction or in several.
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
        assert_eq!(count(&session, "transfer_bad.t"), "1992");
        let mut bad: Vec<_> = done.examples.iter().map(|bad| bad.line).collect();
        bad.sort_unstable();
        assert_eq!(bad, [11, 22, 32, 42, 52, 62, 72, 82]);
        let reason = |line| {
            let bad: &BadRow = done.examples.iter().find(|bad| bad.line == line).unwrap();
            bad.reason.clone()
        };
        assert_eq!(reason(22), "id: “x20” isn't a number.");
        assert!(reason(32).contains("null value in column \"name\""));
        assert!(reason(42).contains("check constraint"));
        assert!(reason(52).contains("foreign key"));
        assert!(reason(62).contains("duplicate key"));
        assert_eq!(reason(82), "It has 2 values instead of 4.");
        let text = fs::read_to_string(&rejects).unwrap();
        assert!(text.starts_with("line,problem,id,name,n,p\n"));
        assert!(
            text.contains("\n22,id: “x20” isn't a number.,x20,a,1,1\n"),
            "{text}"
        );
    }

    // Too many bad rows take everything back.
    import.commit = Commit::AtEnd;
    import.on_error = OnError::Skip {
        limit: Some(3),
        rejects: None,
    };
    let error = start(&import, &connection).unwrap_err();
    assert!(
        error.message.starts_with("More than 3 rows don't fit."),
        "{error}"
    );
    assert_eq!(
        count(&session, "transfer_bad.t"),
        "1992",
        "not even truncated"
    );

    // Trouble with the table itself isn't the fault of the rows.
    import.table = ObjectName::new("transfer_bad", "missing");
    let error = start(&import, &connection).unwrap_err();
    assert!(error.message.contains("does not exist"), "{error}");
    run(&session, "drop schema transfer_bad cascade");
}

#[test]
fn rows_that_are_there_already() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists transfer_merge cascade; create schema transfer_merge; \
         create table transfer_merge.t (\"Id\" int generated always as identity primary key, \
         a text, b text default 'kept'); \
         insert into transfer_merge.t (a, b) values ('old 1', 'x'), ('old 2', 'x')",
    );
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.csv");
    fs::write(&path, "Id,a\n2,new 2\n3,first 3\n3,last 3\n").unwrap();
    let mut import = job(&path, "transfer_merge.t", &["Id", "a"]);
    let table = "select \"Id\", a, b from transfer_merge.t order by 1";
    let text = |rows: Vec<Vec<Option<String>>>| -> Vec<String> {
        let row =
            |row: Vec<Option<String>>| row.into_iter().flatten().collect::<Vec<_>>().join("|");
        rows.into_iter().map(row).collect()
    };
    assert!(
        start(&import, &connection)
            .unwrap_err()
            .message
            .contains("duplicate key")
    );

    import.mode = ImportMode::Skip;
    let done = start(&import, &connection).unwrap();
    assert_eq!((done.written, done.skipped), (1, 2));
    let found = text(rows(&session, table));
    assert_eq!(found, ["1|old 1|x", "2|old 2|x", "3|first 3|kept"]);

    import.mode = ImportMode::Update {
        key: vec!["Id".into()],
    };
    start(&import, &connection).unwrap();
    let found = text(rows(&session, table));
    assert_eq!(found, ["1|old 1|x", "2|new 2|x", "3|last 3|kept"]);
    run(&session, "drop schema transfer_merge cascade");
}

#[test]
fn new_tables_come_and_go_with_the_import() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists transfer_new cascade; create schema transfer_new",
    );
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.csv");
    fs::write(
        &path,
        "Name;Preis;Datum\nOtter;1.234,50;24.12.2025\nBiber;x;1.1.2026\n",
    )
    .unwrap();
    let mut import = job(&path, "transfer_new.t", &[]);
    let control = |limit| {
        let (path, format) = (path.clone(), import.format.clone());
        Running::start(move |control| guess(&path, &format, limit, control)).result_blocking()
    };
    let guessed = control(1).unwrap();
    assert!(!guessed.is_whole);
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
    let statements = import.statements(dialect);
    assert_eq!(
        statements[0],
        "create table \"transfer_new\".\"t\" (\n    \"name\" text,\n    \"preis\" numeric,\n    \
         \"datum\" date\n)"
    );
    let error = start(&import, &connection).unwrap_err();
    assert_eq!(error.message, "Line 3: preis: “x” isn't a number.");
    let exists = "select to_regclass('transfer_new.t')";
    assert_eq!(rows(&session, exists), [[None]]);
    import.on_error = OnError::Skip {
        limit: None,
        rejects: None,
    };
    start(&import, &connection).unwrap();
    let found = rows(&session, "select * from transfer_new.t");
    let wanted = ["Otter", "1234.50", "2025-12-24"].map(|text| Some(text.to_owned()));
    assert_eq!(found, [wanted]);

    // A type can't smuggle in a statement.
    import.create.as_mut().unwrap().columns[0].type_name = "text); drop schema x; --".into();
    assert!(import.problem(dialect).is_some());
    run(&session, "drop schema transfer_new cascade");
}

#[test]
fn cancelling_and_read_only_connections_change_nothing() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists transfer_cancel cascade; create schema transfer_cancel; \
         create table transfer_cancel.t (id int); insert into transfer_cancel.t values (-1)",
    );
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.csv");
    let ids = (0..600_000).map(|id| format!("{id}\n"));
    fs::write(&path, format!("id\n{}", ids.collect::<String>())).unwrap();
    let mut import = job(&path, "transfer_cancel.t", &["id"]);
    import.truncate = true;
    let mut running = import.clone().start(connection.clone());
    while block_on(running.progress()).unwrap().rows == 0 {}
    running.cancel();
    let error = running.result_blocking().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(count(&session, "transfer_cancel.t"), "1");

    let (_core, reader) = open(|profile| profile.params.read_only = true).unwrap();
    import.truncate = false;
    let error = start(&import, &reader).unwrap_err();
    assert!(error.message.contains("read-only"), "{error}");
    assert_eq!(count(&session, "transfer_cancel.t"), "1");
    run(&session, "drop schema transfer_cancel cascade");
}
