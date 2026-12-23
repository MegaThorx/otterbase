use std::time::{Duration, SystemTime, UNIX_EPOCH};

use otterbase_core::LogEntry;
use rusqlite::params;
use uuid::Uuid;

use crate::{Reply, Store};

/// Statements the user ran.
pub struct History<'a>(&'a Store);

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub id: i64,
    pub connection_id: Option<Uuid>,
    /// `user@host/database`
    pub connection: String,
    pub sql: String,
    pub started: SystemTime,
    pub elapsed: Duration,
    pub rows: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HistoryFilter {
    pub connection_id: Option<Uuid>,
    /// Only statements that contain this, ignoring case.
    pub text: String,
    /// Only entries older than this one, to read further back.
    pub before: Option<i64>,
    pub limit: u32,
}

impl Default for HistoryFilter {
    fn default() -> Self {
        Self {
            connection_id: None,
            text: String::new(),
            before: None,
            limit: 200,
        }
    }
}

impl Store {
    pub fn history(&self) -> History<'_> {
        History(self)
    }
}

impl History<'_> {
    /// Log entries have no passwords in them, which is why this takes one and
    /// not just any text.
    pub fn add(&self, entry: &LogEntry) -> Reply<()> {
        let entry = entry.clone();
        self.0.run(move |db| {
            let started = entry.started.duration_since(UNIX_EPOCH).unwrap_or_default();
            db.prepare_cached(
                "insert into history
                   (connection_id, connection, sql, started_ms, elapsed_us, rows, error)
                 values (?, ?, ?, ?, ?, ?, ?)",
            )?
            .execute(params![
                entry.profile.map(|id| id.to_string()),
                entry.connection,
                entry.sql,
                started.as_millis() as i64,
                entry.elapsed.as_micros() as i64,
                entry.rows.map(|rows| rows as i64),
                entry.error,
            ])?;
            Ok(())
        })
    }

    /// The newest first.
    pub fn list(&self, filter: HistoryFilter) -> Reply<Vec<HistoryEntry>> {
        self.0.run(move |db| {
            let mut statement = db.prepare_cached(
                "select id, connection_id, connection, sql, started_ms, elapsed_us, rows, error
                 from history
                 where (?1 is null or connection_id = ?1)
                   and (?2 is null or id < ?2)
                   and (?3 = '' or instr(lower(sql), lower(?3)) > 0)
                 order by id desc limit ?4",
            )?;
            let rows = statement.query_map(
                params![
                    filter.connection_id.map(|id| id.to_string()),
                    filter.before,
                    filter.text,
                    filter.limit
                ],
                |row| {
                    let connection_id: Option<String> = row.get(1)?;
                    let started = Duration::from_millis(row.get::<_, i64>(4)?.unsigned_abs());
                    let elapsed = row.get::<_, i64>(5)?.unsigned_abs();
                    let rows: Option<i64> = row.get(6)?;
                    Ok(HistoryEntry {
                        id: row.get(0)?,
                        connection_id: connection_id.and_then(|id| id.parse().ok()),
                        connection: row.get(2)?,
                        sql: row.get(3)?,
                        started: UNIX_EPOCH + started,
                        elapsed: Duration::from_micros(elapsed),
                        rows: rows.map(i64::unsigned_abs),
                        error: row.get(7)?,
                    })
                },
            )?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    pub fn delete(&self, id: i64) -> Reply<()> {
        self.0.run(move |db| {
            db.execute("delete from history where id = ?", [id])?;
            Ok(())
        })
    }

    /// Deletes the oldest entries, so that at most `keep` are left.
    pub fn trim(&self, keep: u32) -> Reply<()> {
        self.0.run(move |db| {
            db.prepare_cached(
                "delete from history
                 where id <= (select id from history order by id desc limit 1 offset ?)",
            )?
            .execute([keep])?;
            Ok(())
        })
    }

    pub fn clear(&self) -> Reply<()> {
        self.0.run(|db| {
            db.execute("delete from history", [])?;
            Ok(())
        })
    }
}
