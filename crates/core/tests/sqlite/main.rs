//! SQLite needs no server, so these tests always run. Every one has files of
//! its own.

#[path = "../common/mod.rs"]
mod common;

mod admin;
mod assist;
mod catalog;
mod compare_copy;
mod compare_rows;
mod compare_schemas;
mod connecting;
mod data;
mod design;
mod rebuild;
mod running;
mod transfer;

use std::path::Path;

use common::{fetch, open_url, run};
use otterbase_core::{Connection, ConnectionProfile, Core, QueryEvent, Session};

/// A database in a folder that goes with it.
pub struct File {
    pub folder: tempfile::TempDir,
    pub path: String,
    pub connection: Connection,
    pub core: Core,
}

impl File {
    pub fn new(sql: &str) -> Self {
        Self::with(sql, |_| {})
    }

    pub fn with(sql: &str, change: impl FnOnce(&mut ConnectionProfile)) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("test ü.db").to_str().unwrap().to_owned();
        otterbase_core::driver::by_id("sqlite")
            .unwrap()
            .create_file(&path)
            .unwrap();
        let direct = rusqlite::Connection::open(&path).unwrap();
        direct.execute_batch(sql).unwrap();
        drop(direct);
        let (core, connection) = open_url(&path, change);
        Self {
            folder,
            path,
            connection,
            core,
        }
    }

    pub fn session(&self) -> Session {
        self.connection
            .open_session()
            .recv_blocking()
            .unwrap()
            .unwrap()
    }

    /// Another program that has the file open.
    pub fn other(&self) -> rusqlite::Connection {
        other(Path::new(&self.path))
    }
}

pub fn other(path: &Path) -> rusqlite::Connection {
    let other = rusqlite::Connection::open(path).unwrap();
    other.busy_timeout(std::time::Duration::ZERO).unwrap();
    other
}

/// Rows as text, with `NULL` for that.
pub fn all(session: &Session, sql: &str) -> Vec<Vec<String>> {
    let rows = match fetch(session, sql) {
        Ok(rows) => rows,
        Err(error) => panic!("{error}\n{sql}"),
    };
    let columns = rows.columns().len();
    let texts = rows.iter().map(|row| {
        (0..columns)
            .map(|ix| row.get(ix).unwrap_or("NULL").to_owned())
            .collect()
    });
    texts.collect()
}

pub fn one(session: &Session, sql: &str) -> String {
    all(session, sql)[0][0].clone()
}

pub fn count(events: &[QueryEvent]) -> usize {
    let count = |event: &QueryEvent| match event {
        QueryEvent::Rows(batch) => batch.rows(),
        _ => 0,
    };
    events.iter().map(count).sum()
}

pub fn setup(session: &Session, sql: &str) {
    run(session, sql);
}
