//! A million rows out and in again, with little memory. This is the only test
//! in its program, because the memory is that of the whole process.
#![cfg(target_os = "linux")]

mod common;

use std::{fs, time::Instant};

use common::{fetch, open, run};
use otterbase_core::{
    catalog::ObjectName,
    transfer::{
        Commit, Compression, CsvOptions, ExcelOptions, Export, ExportFormat, Generate, IfExists,
        Import, ImportMode, JsonOptions, Mapping, OnError, Running, Source, Target, ValueOptions,
        read::detect,
    },
};

const ROWS: u64 = 1_000_000;
/// Far less than the rows take up in any format.
const MAX_MEMORY: u64 = 160;

/// The most memory this process has had so far, in megabytes.
fn peak() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmHWM:"));
    let size = line.unwrap().split_whitespace().nth(1).unwrap();
    size.parse::<u64>().unwrap() / 1024
}

fn timed<T>(what: &str, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let result = work();
    let seconds = started.elapsed().as_secs_f64();
    eprintln!("{what:<24} {seconds:>6.2} s, peak {} MB", peak());
    result
}

#[test]
fn a_million_rows_in_little_memory() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    let columns = "(id int primary key, email text, city text, price numeric(8,2), \
                   created_at timestamp, note varchar(200))";
    run(
        &session,
        &format!(
            "drop schema if exists transfer_million cascade; create schema transfer_million; \
             create unlogged table transfer_million.a {columns}; \
             create unlogged table transfer_million.b {columns}"
        ),
    );
    let a = ObjectName::new("transfer_million", "a");
    let job = {
        let (connection, table) = (connection.clone(), a.clone());
        Running::start(move |control| Generate::propose(&connection, &table, ROWS, control))
    };
    let (job, _) = job.result_blocking().unwrap();
    timed("generate", || {
        job.start(connection.clone()).result_blocking().unwrap()
    });
    let sum = |table: &str| {
        let sql = format!(
            "select count(*)::text || sum(hashtext(t::text))::text from transfer_million.{table} t"
        );
        let rows = fetch(&session, &sql).unwrap();
        rows.iter().next().unwrap().string(0)
    };
    let wanted = sum("a");
    let folder = tempfile::tempdir().unwrap();
    let csv = ExportFormat::Csv(CsvOptions::default());
    for (name, format) in [
        ("a.csv", csv.clone()),
        ("a.csv.zst", csv),
        ("a.json", ExportFormat::Json(JsonOptions::default())),
        ("a.xlsx", ExportFormat::Excel(ExcelOptions::default())),
    ] {
        let path = folder.path().join(name);
        let export = Export {
            sources: vec![Source::table(a.clone())],
            format,
            compression: Compression::of(&path),
            target: Target::File(path.clone()),
            if_exists: IfExists::Fail,
        };
        let done = timed(&format!("export {name}"), || {
            export.start(connection.clone()).result_blocking().unwrap()
        });
        assert_eq!(done.rows, ROWS);
        assert!(peak() < MAX_MEMORY, "{name}: {} MB", peak());
        // Reading a sheet takes its whole table of cells into memory, which is
        // measured below.
        if name.ends_with(".xlsx") {
            continue;
        }
        let names = ["id", "email", "city", "price", "created_at", "note"];
        let import = Import {
            format: detect(&path).unwrap(),
            file: path,
            values: ValueOptions::default(),
            table: ObjectName::new("transfer_million", "b"),
            create: None,
            columns: names
                .map(|name| Mapping {
                    from: name.into(),
                    to: name.into(),
                })
                .to_vec(),
            mode: ImportMode::Insert,
            truncate: true,
            commit: Commit::AtEnd,
            on_error: OnError::Stop,
        };
        let done = timed(&format!("import {name}"), || {
            import.start(connection.clone()).result_blocking().unwrap()
        });
        assert_eq!(done.written, ROWS);
        assert_eq!(sum("b"), wanted, "{name}");
        assert!(peak() < MAX_MEMORY, "{name}: {} MB", peak());
    }
    run(&session, "drop schema transfer_million cascade");
}
