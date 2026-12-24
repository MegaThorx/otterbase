//! Rows in and out of files, and whole databases.

use std::{
    fs,
    path::{Path, PathBuf},
};

use otterbase_core::{catalog::*, transfer::read::*, transfer::*};

use crate::{File, all, one, other, setup};

/// Every kind of value in columns of every kind.
const HOSTILE: &str = "
create table v (id integer primary key, i integer, r real, n numeric, t text, b blob, x,
    d datetime, j json, f boolean, g text as (t || 'x'));
insert into v (id, i, r, n, t, b, x, d, j, f) values
    (1, 9223372036854775807, 0.1, 12.5, 'a''b', x'00ff', 5, '2024-02-29T10:00:00+02:00', '{\"a\": [1, 2]}', 1),
    (2, -9223372036854775808, 1e300, 5, '', x'', '5', 1709200000, '\"text\"', 0),
    (3, 0, -0.5, 'text', 'null', null, 5.0, 2460369.5, 'not json', null),
    (4, null, 9e999, null, char(10, 13, 9, 34, 92, 59), x'e9', x'35', '29.02.2024', '[]', 'maybe'),
    (5, 1.5, null, -7, 'é🦦', x'3078', 'NULL', '', null, 1),
    (6, 'abc', 'abc', '007x', '007', 'text', 1e-7, null, '5', 1),
    (7, 1, 1.0, 1e18, '0x41', x'41', '0x41', 'now', 'null', 1),
    (8, 1, 123456789.123456789, 1, 'a' || char(0) || 'b', x'00', '1.0', null, null, 0),
    (9, 1, 1, 1, cast(x'e9' as text), x'00', cast(x'c3' as text), null, null, 0);
";

const EXACT: &str = "select id, typeof(i), quote(i), typeof(r), quote(r), typeof(n), quote(n),
    typeof(t), hex(t), typeof(b), hex(b), typeof(x), quote(x), hex(x), typeof(d), quote(d),
    typeof(j), quote(j), typeof(f), quote(f) from v order by id";

fn table(name: &str) -> Source {
    Source::table(ObjectName::new("main", name))
}

fn export(file: &File, sources: Vec<Source>, format: ExportFormat, name: &str) -> PathBuf {
    let path = file.folder.path().join(name);
    let job = Export {
        sources,
        format,
        compression: Compression::None,
        target: Target::File(path.clone()),
        if_exists: IfExists::Replace,
    };
    job.start(file.connection.clone())
        .result_blocking()
        .unwrap();
    path
}

fn restore(file: &File, path: &Path) -> Result<Vec<String>, JobError> {
    let is_copy = std::fs::read(path).is_ok_and(|bytes| bytes.starts_with(b"SQLite format 3"));
    let job = Restore {
        clean: is_copy,
        ..Restore::new(path.to_owned())
    };
    job.start(file.connection.clone()).result_blocking()
}

fn import(table: &str, path: PathBuf, format: InputFormat, columns: &[&str]) -> Import {
    let same = |name: &&str| Mapping {
        from: (*name).into(),
        to: (*name).into(),
    };
    Import {
        file: path,
        format,
        values: ValueOptions::default(),
        table: ObjectName::new("main", table),
        create: None,
        columns: columns.iter().map(same).collect(),
        mode: ImportMode::Insert,
        truncate: false,
        commit: Commit::AtEnd,
        on_error: OnError::Stop,
    }
}

#[test]
fn values_in_sql_are_exactly_the_same() {
    let from = File::new(HOSTILE);
    let options = InsertOptions {
        definitions: true,
        ..InsertOptions::default()
    };
    let path = export(&from, vec![table("v")], ExportFormat::Sql(options), "v.sql");
    let to = File::new("");
    restore(&to, &path).unwrap();
    let (before, after) = (from.session(), to.session());
    assert_eq!(all(&before, EXACT), all(&after, EXACT));
    let sql = "select sql from sqlite_schema";
    assert_eq!(all(&before, sql), all(&after, sql));
}

#[test]
fn values_survive_json() {
    let from = File::new(HOSTILE);
    let format = ExportFormat::Json(JsonOptions::default());
    let path = export(&from, vec![table("v")], format, "v.json");
    let session = from.session();
    setup(
        &session,
        "create table old as select * from v; delete from v",
    );
    let columns = ["id", "i", "r", "n", "t", "b", "x", "d", "j", "f"];
    let mut job = import("v", path, InputFormat::Json(Default::default()), &columns);
    job.on_error = OnError::Skip {
        limit: None,
        rejects: None,
    };
    let done = job
        .start(from.connection.clone())
        .result_blocking()
        .unwrap();
    // Text in columns for numbers is something the file can't have meant.
    let bad: Vec<_> = done.examples.iter().map(|bad| bad.reason.clone()).collect();
    assert_eq!(
        bad,
        [
            "n: “text” isn't a number.",
            "f: “maybe” isn't a number.",
            "i: “abc” isn't a number.",
        ]
    );
    let differs = all(
        &session,
        "select v.id, typeof(v.x), typeof(o.x) from v join old o using (id)
         where v.i is not o.i or v.r is not o.r or v.n is not o.n or v.t is not o.t
            or v.b is not o.b or v.d is not o.d or v.f is not o.f
            or typeof(v.x) <> typeof(o.x) or v.x is not o.x",
    );
    // JSON has no text that is broken, and shows its bytes instead.
    assert_eq!(differs, [["9", "text", "text"]]);
}

#[test]
fn numbers_that_would_change_are_refused() {
    let file =
        File::new("create table t (id integer primary key, d decimal(30,10), i integer, f bool)");
    let path = file.folder.path().join("t.csv");
    let text = "id,d,i,f\n1,12345678901234567890.123,5,yes\n2,12.50,9223372036854775807,no\n\
                3,1,9223372036854775808,true\n4,\"0.1\",12.00,0\n";
    fs::write(&path, text).unwrap();
    let mut job = import(
        "t",
        path,
        InputFormat::Csv(CsvInput::default()),
        &["id", "d", "i", "f"],
    );
    job.on_error = OnError::Skip {
        limit: None,
        rejects: None,
    };
    let done = job
        .start(file.connection.clone())
        .result_blocking()
        .unwrap();
    assert_eq!((done.read, done.written, done.bad), (4, 2, 2), "{done:?}");
    assert_eq!(
        done.examples[0].reason,
        "d: “12345678901234567890.123” has more digits than SQLite keeps in a column for numbers."
    );
    let rows = all(
        &file.session(),
        "select id, quote(d), quote(i), quote(f) from t",
    );
    assert_eq!(
        rows,
        [
            ["2", "12.5", "9223372036854775807", "0"],
            ["4", "0.1", "12", "0"]
        ]
    );
}

#[test]
fn rows_that_are_there_already() {
    let file = File::new(
        "create table t (id integer primary key, code text unique, n);
         insert into t values (1, 'a', 1), (2, 'b', 2)",
    );
    let path = file.folder.path().join("t.csv");
    fs::write(&path, "id,code,n\n1,a,10\n3,c,30\n").unwrap();
    let run = |mode, commit| {
        let format = InputFormat::Csv(CsvInput::default());
        let mut job = import("t", path.clone(), format, &["id", "code", "n"]);
        job.mode = mode;
        job.commit = commit;
        job.start(file.connection.clone()).result_blocking()
    };
    let session = file.session();
    let rows = || {
        all(&session, "select * from t order by id")
            .concat()
            .join(" ")
    };
    let error = run(ImportMode::Insert, Commit::AtEnd).unwrap_err();
    assert_eq!(error.message, "Line 2: UNIQUE constraint failed: t.id");
    assert_eq!(rows(), "1 a 1 2 b 2");
    let done = run(ImportMode::Skip, Commit::EachBatch).unwrap();
    assert_eq!((done.written, done.skipped), (1, 1));
    assert_eq!(rows(), "1 a 1 2 b 2 3 c 30");
    let by_code = || ImportMode::Update {
        key: vec!["code".into()],
    };
    assert_eq!(run(by_code(), Commit::AtEnd).unwrap().written, 2);
    assert_eq!(rows(), "1 a 10 2 b 2 3 c 30");
    // Found by one key, it must not push out a row with the other.
    fs::write(&path, "id,code,n\n2,a,99\n").unwrap();
    let error = run(by_code(), Commit::AtEnd).unwrap_err();
    assert_eq!(error.message, "Line 2: UNIQUE constraint failed: t.id");
    assert_eq!(rows(), "1 a 10 2 b 2 3 c 30");
}

const SHOP: &str = "
pragma user_version = 7;
create table customers (id integer primary key autoincrement, name text not null unique);
create table orders (id integer primary key, customer int references customers (id),
    parent int references orders (id));
create table notes (body text);
create table pairs (a, b, primary key (a, b)) without rowid;
create view names as select name from customers;
create index by_customer on orders (customer);
create table log (what text);
create trigger logged after insert on customers begin insert into log values (new.name); end;
insert into customers values (1, 'Ada'), (5, 'Bob'), (9, 'Cy');
delete from customers where id = 9;
insert into orders values (1, 5, 2), (2, 1, null);
insert into notes values ('first'), ('second'), ('third');
delete from notes where body = 'first';
insert into pairs values (1, 'x'), ('1', 'x');
create virtual table words using fts5(body, content='notes', content_rowid='rowid');
insert into words (words) values ('rebuild');
create virtual table own using fts5(title, body);
insert into own (rowid, title, body) values (7, 'otter', 'lives in rivers');
create virtual table boxes using rtree(id, x0, x1);
insert into boxes values (1, 0.5, 2.5);
analyze;
";

const SHOP_LOOK: [&str; 11] = [
    "select type, name, sql from sqlite_schema where name not like 'sqlite_stat%' order by 1, 2",
    "select * from customers",
    "select * from orders",
    "select rowid, * from notes",
    "select typeof(a), a, b from pairs",
    "select * from log",
    "select rowid, * from words where words match 'second'",
    "select rowid, * from own where own match 'rivers'",
    "select * from boxes",
    "select * from sqlite_sequence",
    "pragma user_version",
];

fn assert_same(from: &File, to: &File) {
    let (before, after) = (from.session(), to.session());
    for look in SHOP_LOOK {
        assert_eq!(all(&before, look), all(&after, look), "{look}");
    }
    assert_eq!(one(&after, "pragma integrity_check"), "ok");
    assert!(all(&after, "pragma foreign_key_check").is_empty());
}

fn back_up(file: &File, format: BackupFormat, name: &str) -> PathBuf {
    let path = file.folder.path().join(name);
    let job = Backup {
        format,
        ..Backup::new(path.clone())
    };
    let size = job.start(file.connection.clone()).result_blocking();
    assert!(size.unwrap() > 0);
    path
}

#[test]
fn a_script_brings_everything_back() {
    let from = File::new(SHOP);
    let path = back_up(&from, BackupFormat::Sql, "shop.sql");
    let to = File::new("");
    restore(&to, &path).unwrap();
    assert_same(&from, &to);
    // It is a script like any other, for other programs too.
    let direct = File::new(&fs::read_to_string(&path).unwrap());
    assert_same(&from, &direct);
    let error = restore(&to, &path).unwrap_err();
    assert!(error.message.contains("already exists"), "{error}");
    assert_same(&from, &to);
    let packed = back_up(&from, BackupFormat::Sql, "shop.sql.gz");
    let again = File::new("");
    restore(&again, &packed).unwrap();
    assert_same(&from, &again);
}

#[test]
fn a_copy_replaces_everything() {
    let from = File::new(SHOP);
    let path = back_up(&from, BackupFormat::Custom, "shop copy.db");
    assert!(is_archive(&path).unwrap());
    let to = File::new("create table gone (a); insert into gone values (1)");
    let open = to.session();
    assert_eq!(one(&open, "select a from gone"), "1");
    restore(&to, &path).unwrap();
    assert_same(&from, &to);
    // Sessions that were open see it as well.
    assert_eq!(one(&open, "select count(*) from customers"), "2");
    let error = back_up_error(&from, "shop copy.db");
    assert!(error.contains("exists already"), "{error}");
}

fn back_up_error(file: &File, name: &str) -> String {
    let job = Backup::new(file.folder.path().join(name));
    let result = job.start(file.connection.clone()).result_blocking();
    result.unwrap_err().message
}

#[test]
fn copies_between_different_kinds_of_files() {
    for (from_mode, to_mode, size) in [
        ("wal", "delete", 4096),
        ("delete", "wal", 4096),
        ("delete", "wal", 1024),
        ("wal", "wal", 8192),
        ("delete", "delete", 512),
    ] {
        let from = File::new(&format!(
            "pragma page_size = {size}; vacuum; pragma journal_mode = {from_mode}; {SHOP}"
        ));
        let writer = from.other();
        writer
            .execute_batch("insert into notes values ('late')")
            .unwrap();
        let path = back_up(&from, BackupFormat::Custom, "copy.db");
        let to = File::new(&format!(
            "pragma journal_mode = {to_mode}; create table gone (a)"
        ));
        let open = to.session();
        assert_eq!(one(&open, "select count(*) from gone"), "0");
        restore(&to, &path).unwrap_or_else(|error| panic!("{from_mode} {to_mode} {size}: {error}"));
        assert_same(&from, &to);
        assert_eq!(one(&open, "select count(*) from notes"), "3");
    }
}

#[test]
fn a_failed_restore_changes_nothing() {
    let from = File::new(SHOP);
    let path = back_up(&from, BackupFormat::Custom, "copy.db");
    let to = File::new("create table kept (a); insert into kept values (1)");
    // Locked by somebody else.
    let writer = other(to.path.as_ref());
    writer.execute_batch("begin immediate").unwrap();
    let mut profile = to.connection.profile().clone();
    profile
        .params
        .options
        .insert("busy_timeout".into(), "100".into());
    let error = restore(&to, &path).unwrap_err();
    assert!(error.message.contains("locked"), "{error}");
    writer.execute_batch("rollback").unwrap();
    // Damaged in the middle.
    let mut bytes = fs::read(&path).unwrap();
    for byte in &mut bytes[4096..12000] {
        *byte = 0x55;
    }
    let broken = to.folder.path().join("broken.db");
    fs::write(&broken, &bytes).unwrap();
    let error = restore(&to, &broken).unwrap_err();
    assert!(!error.message.is_empty(), "{error}");
    assert_eq!(one(&to.session(), "select a from kept"), "1");
    assert_eq!(one(&to.session(), "pragma integrity_check"), "ok");
}

#[test]
fn test_data_fits() {
    let file = File::new(SHOP);
    let session = file.session();
    let control_job = |table: &str| {
        let name = ObjectName::new("main", table);
        let connection = file.connection.clone();
        Running::start(move |control| {
            let (job, _) = Generate::propose(&connection, &name, 500, control)?;
            job.run(&connection, control)
        })
        .result_blocking()
    };
    assert_eq!(control_job("customers").unwrap(), 500);
    assert_eq!(control_job("orders").unwrap(), 500);
    assert_eq!(control_job("notes").unwrap(), 500);
    assert_eq!(one(&session, "select count(*) from customers"), "502");
    assert!(all(&session, "pragma foreign_key_check").is_empty());
}
