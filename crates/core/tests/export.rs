//! Whole exports to real files.

mod common;

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use calamine::{Data, Reader, Xlsx, open_workbook};
use common::{block_on, fetch, open, run};
use otterbase_core::{
    Connection, Session,
    catalog::ObjectName,
    transfer::{
        Compression, CsvOptions, ErrorKind, ExcelOptions, Export, ExportFormat, IfExists,
        InsertOptions, JsonOptions, Source, Target,
    },
};

fn session(connection: &Connection) -> Session {
    connection.open_session().recv_blocking().unwrap().unwrap()
}

fn job(source: Source, format: ExportFormat, path: &Path) -> Export {
    Export {
        sources: vec![source],
        format,
        compression: Compression::of(path),
        target: Target::File(path.to_owned()),
        if_exists: IfExists::Fail,
    }
}

fn query(sql: &str) -> Source {
    Source::Query {
        sql: sql.into(),
        name: "result".into(),
        table: None,
    }
}

fn names(folder: &Path) -> Vec<String> {
    let files = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = files
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn tables_to_each_format() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists transfer_export cascade; create schema transfer_export; \
         create table transfer_export.\"Odd name\" (id int generated always as identity primary key, \
         \"it's\" text, twice int generated always as (id * 2) stored, n numeric(30,2)); \
         insert into transfer_export.\"Odd name\" (\"it's\", n) values \
         ('a, \"b\"', 12345678901234567890.10), ('', null), (null, 1.50); \
         create table transfer_export.b (x text); insert into transfer_export.b values ('b')",
    );
    let folder = tempfile::tempdir().unwrap();
    let odd = Source::table(ObjectName::new("transfer_export", "Odd name"));
    let export = |format, name: &str| {
        let path = folder.path().join(name);
        let done = job(odd.clone(), format, &path).start(connection.clone());
        assert_eq!(done.result_blocking().unwrap().rows, 3);
        fs::read_to_string(path).unwrap_or_default()
    };
    assert_eq!(
        export(ExportFormat::Csv(CsvOptions::default()), "a.csv"),
        "id,it's,twice,n\n1,\"a, \"\"b\"\"\",2,12345678901234567890.10\n2,\"\",4,\n3,,6,1.50\n"
    );
    assert_eq!(
        export(ExportFormat::Json(JsonOptions::default()), "a.json"),
        "[\n  {\"id\": 1, \"it's\": \"a, \\\"b\\\"\", \"twice\": 2, \"n\": 12345678901234567890.10},\n  \
         {\"id\": 2, \"it's\": \"\", \"twice\": 4, \"n\": null},\n  \
         {\"id\": 3, \"it's\": null, \"twice\": 6, \"n\": 1.50}\n]\n"
    );
    let sql = export(ExportFormat::Sql(InsertOptions::default()), "a.sql");
    assert_eq!(
        sql,
        "begin;\ninsert into \"transfer_export\".\"Odd name\" (\"id\", \"it's\", \"n\") overriding \
         system value values\n  (1, 'a, \"b\"', 12345678901234567890.10),\n  (2, '', null),\n  \
         (3, null, 1.50);\ncommit;\n"
    );
    export(ExportFormat::Excel(ExcelOptions::default()), "a.xlsx");

    // Running the SQL gives the same rows again.
    run(&session, "truncate transfer_export.\"Odd name\"");
    run(&session, &sql);
    assert_eq!(
        export(ExportFormat::Csv(CsvOptions::default()), "b.csv"),
        fs::read_to_string(folder.path().join("a.csv")).unwrap()
    );

    // Several tables: a folder with files, or one file with all.
    let many = folder.path().join("many");
    let mut both = job(odd, ExportFormat::Csv(CsvOptions::default()), &many);
    let table = Source::table(ObjectName::new("transfer_export", "b"));
    both.sources.push(table);
    let start = |job: &Export| job.clone().start(connection.clone()).result_blocking();
    let done = start(&both).unwrap();
    assert_eq!((done.rows, done.files.len()), (4, 2));
    assert_eq!(names(&many), ["Odd name.csv", "b.csv"]);
    // One file is in the way, so none is written.
    fs::remove_file(many.join("Odd name.csv")).unwrap();
    let error = start(&both).unwrap_err();
    assert_eq!(error.kind, ErrorKind::File);
    assert!(error.message.contains("b.csv exists already"), "{error}");
    assert_eq!(names(&many), ["b.csv"]);

    both.format = ExportFormat::Excel(ExcelOptions::default());
    both.target = Target::File(folder.path().join("both.xlsx"));
    assert_eq!(start(&both).unwrap().files.len(), 1);
    let mut book: Xlsx<_> = open_workbook(folder.path().join("both.xlsx")).unwrap();
    assert_eq!(book.sheet_names(), ["Odd name", "b"]);
    let sheet = book.worksheet_range("Odd name").unwrap();
    let cell = |row, column| sheet.get_value((row, column)).cloned().unwrap_or_default();
    assert_eq!(cell(0, 1), Data::String("it's".into()));
    assert_eq!(cell(1, 0), Data::Float(1.0));
    assert_eq!(cell(1, 3), Data::String("12345678901234567890.10".into()));
    assert_eq!(cell(2, 1), Data::String(String::new()));
    assert_eq!(cell(3, 1), Data::Empty);
    assert_eq!(cell(3, 3), Data::Float(1.5));

    run(&session, "drop schema transfer_export cascade");
}

#[test]
fn a_failed_or_cancelled_export_changes_nothing() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let folder = tempfile::tempdir().unwrap();
    for (name, format) in [
        ("a.csv", ExportFormat::Csv(CsvOptions::default())),
        ("a.csv.gz", ExportFormat::Csv(CsvOptions::default())),
        ("a.csv.zst", ExportFormat::Csv(CsvOptions::default())),
        ("a.xlsx", ExportFormat::Excel(ExcelOptions::default())),
    ] {
        let path = folder.path().join(name);
        fs::write(&path, "old").unwrap();
        // Fails when a part is written.
        let sql = "select n, 1 / (50000 - n) from generate_series(1, 60000) n";
        let mut failing = job(query(sql), format, &path);
        failing.if_exists = IfExists::Replace;
        let error = failing.clone().start(connection.clone()).result_blocking();
        assert_eq!(error.unwrap_err().kind, ErrorKind::Database);

        let mut endless = failing;
        endless.sources = vec![query("select generate_series(1, 1000000000) as n")];
        let mut running = endless.start(connection.clone());
        while block_on(running.progress()).unwrap().rows < 10_000 {}
        let started = Instant::now();
        running.cancel();
        let error = running.result_blocking().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    }
    assert_eq!(names(folder.path()).len(), 4, "temporary files are gone");
}

#[cfg(target_os = "linux")]
#[test]
fn full_and_forbidden_places() {
    use std::os::unix::fs::PermissionsExt;
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let csv = || ExportFormat::Csv(CsvOptions::default());
    let start = |job: Export| job.start(connection.clone()).result_blocking().unwrap_err();
    let rows = "select n from generate_series(1, 1000000) n";
    let error = start(job(query(rows), csv(), Path::new("/dev/full")));
    assert_eq!(
        error.message,
        "result: /dev/full can't be written: there is no space left."
    );
    let excel = ExportFormat::Excel(ExcelOptions::default());
    let error = start(job(query("select 1"), excel, Path::new("/dev/full")));
    assert_eq!(error.kind, ErrorKind::File);

    let folder = tempfile::tempdir().unwrap();
    fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let error = start(job(query(rows), csv(), &folder.path().join("a.csv")));
    assert!(
        error.message.contains("you don't have permission"),
        "{error}"
    );
}

#[test]
fn odd_queries() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let folder = tempfile::tempdir().unwrap();
    let start = |sql: &str, format| {
        let path = folder.path().join("a");
        let mut job = job(query(sql), format, &path);
        job.if_exists = IfExists::Replace;
        let done = job.start(connection.clone()).result_blocking();
        done.map(|_| fs::read_to_string(path).unwrap_or_default())
    };
    let csv = || ExportFormat::Csv(CsvOptions::default());
    assert_eq!(start("select 1 as a where false", csv()).unwrap(), "a\n");
    assert!(
        start("set a.b = 1", csv())
            .unwrap_err()
            .message
            .contains("no rows")
    );
    assert!(
        start("select 1; select 2", csv())
            .unwrap_err()
            .message
            .contains("more than one")
    );
    let long = start(
        "select 1 as a, repeat('x', 32768) as long",
        ExportFormat::Excel(ExcelOptions::default()),
    );
    let message = long.unwrap_err().message;
    assert!(
        message.contains("“long” in row 2 has 32768 characters"),
        "{message}"
    );
}

#[test]
fn sql_that_creates_its_tables() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    let fill = "drop schema if exists transfer_define cascade; create schema transfer_define; ";
    run(
        &session,
        &format!(
            "{fill} create type transfer_define.mood as enum ('ok', 'sad'); \
             create type transfer_define.unused as enum ('x'); \
             create table transfer_define.unused_table (id int); \
             create table transfer_define.b (id serial primary key, name text unique); \
             create table transfer_define.a (id int generated always as identity primary key, \
             b int references transfer_define.b, mood transfer_define.mood default 'ok', \
             twice int generated always as (b * 2) stored); \
             create function transfer_define.refuse() returns trigger language plpgsql as \
             $$ begin raise 'no'; end $$; \
             insert into transfer_define.b (name) values ('x'), ('y'); \
             insert into transfer_define.a (b) values (2), (1); \
             create trigger refuse before insert on transfer_define.a for each row \
             when (new.b = 1) execute function transfer_define.refuse()"
        ),
    );
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.sql");
    let table = |name| Source::table(ObjectName::new("transfer_define", name));
    let export = Export {
        // The first one refers to the second.
        sources: vec![table("a"), table("b")],
        format: ExportFormat::Sql(InsertOptions {
            definitions: true,
            ..InsertOptions::default()
        }),
        compression: Compression::None,
        target: Target::File(path.clone()),
        if_exists: IfExists::Fail,
    };
    export.start(connection.clone()).result_blocking().unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    assert!(!text.contains("unused"), "{text}");
    run(&session, fill);
    run(&session, &text);
    let found = fetch(
        &session,
        "select id, b, mood, twice from transfer_define.a order by id",
    );
    let found = found.unwrap();
    assert_eq!(found.len(), 2, "{text}");
    run(
        &session,
        "insert into transfer_define.b (name) values ('z')",
    );
    let next = "insert into transfer_define.a (b) values (3) returning id";
    let next = fetch(&session, next).unwrap();
    assert_eq!(next.iter().next().unwrap().string(0).as_deref(), Some("3"));
    let refused = fetch(&session, "insert into transfer_define.a (b) values (1)");
    assert!(refused.is_err(), "the trigger is there: {text}");
    run(&session, "drop schema transfer_define cascade");
}
