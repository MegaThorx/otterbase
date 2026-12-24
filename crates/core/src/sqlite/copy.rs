//! Whole databases copied from file to file, page by page. SQLite has no
//! statement for that, only functions, so these are the commands of the
//! `sqlite3` program: `.backup main 'file'` and `.restore main 'file'`.

use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};

use super::{
    dialect::{RULES, SqliteDialect, unquoted},
    error::{CANCELLED, connect_error, problem, query_error},
    open::Shared,
    place,
};
use crate::{
    Dialect as _, QueryError,
    dialect::{TokenKind, tokens},
    private,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    /// Into a new file.
    Backup,
    /// From a file, in place of everything that is there.
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Copy {
    pub direction: Direction,
    pub schema: String,
    pub file: String,
}

/// How long another session of the same database in memory may take.
const PATIENCE: Duration = Duration::from_secs(5);

/// Pages between two looks at whether anybody still wants it.
const PAGES: i32 = 512;

impl Copy {
    pub fn read(statement: &str) -> Option<Self> {
        let rest = statement.trim_start().strip_prefix('.')?;
        let mut words = tokens(rest, &RULES)
            .filter(|token| !matches!(token.kind, TokenKind::Comment | TokenKind::Semicolon))
            .map(|token| &rest[token.range]);
        let direction = match words.next()? {
            "backup" => Direction::Backup,
            "restore" => Direction::Restore,
            _ => return None,
        };
        let copy = Self {
            direction,
            schema: unquoted(words.next()?),
            file: unquoted(words.next()?),
        };
        words.next().is_none().then_some(copy)
    }

    pub fn write(&self) -> String {
        let command = match self.direction {
            Direction::Backup => "backup",
            Direction::Restore => "restore",
        };
        format!(
            ".{command} {} {}",
            SqliteDialect.identifier(&self.schema),
            SqliteDialect.quote_literal(&self.file)
        )
    }

    pub fn run(&self, connection: &mut Connection, shared: &Shared) -> Result<(), QueryError> {
        if !connection.is_autocommit() {
            return Err(QueryError::new(
                "This isn't possible in a transaction. End it first.",
            ));
        }
        match self.direction {
            Direction::Backup => self.back_up(connection, shared),
            Direction::Restore => self.restore(connection, shared),
        }
    }

    fn back_up(&self, connection: &mut Connection, shared: &Shared) -> Result<(), QueryError> {
        if std::fs::metadata(&self.file).is_ok_and(|found| found.len() > 0) {
            return Err(QueryError::new(format!("{} exists already.", self.file)));
        }
        let uri = place::uri(&self.file, "");
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let failed = |error| QueryError::new(connect_error(&self.file, error).message);
        let mut target = Connection::open_with_flags(uri, flags).map_err(failed)?;
        // One moment of the database, however long it takes and whoever writes
        // meanwhile.
        let look = format!(
            "begin; select count(*) from {}.sqlite_schema",
            SqliteDialect.quote_identifier(&self.schema)
        );
        connection.execute_batch(&look).map_err(query_error)?;
        let copied = pages(connection, &self.schema, &mut target, "main", shared);
        let ended = connection.execute_batch("rollback").map_err(query_error);
        copied.and(ended)?;
        target.close().map_err(|(_, error)| failed(error))
    }

    fn restore(&self, connection: &mut Connection, shared: &Shared) -> Result<(), QueryError> {
        let source = open_backup(&self.file)?;
        check(&source, &self.file)?;
        let size = |connection: &Connection, schema: &str| {
            connection.pragma_query_value(Some(schema), "page_size", |row| row.get::<_, i64>(0))
        };
        let journal: String = connection
            .pragma_query_value(Some(&*self.schema), "journal_mode", |row| row.get(0))
            .map_err(query_error)?;
        let wanted = size(connection, &self.schema).map_err(query_error)?;
        if journal != "wal" && journal != "memory"
            || size(&source, "main").map_err(query_error)? == wanted
        {
            return pages(&source, "main", connection, &self.schema, shared);
        }
        // Here the size of a page can't change, so a copy with the right one
        // has to help.
        let folder = tempfile::tempdir().map_err(no_place)?;
        let place = folder.path().join("own");
        private::make_folder(&place).map_err(no_place)?;
        let path = place.join("restore.db").display().to_string();
        source
            .pragma_update(None, "page_size", wanted)
            .and_then(|()| source.execute("vacuum into ?1", [&path]))
            .map_err(query_error)?;
        let source = open_backup(&path)?;
        pages(&source, "main", connection, &self.schema, shared)
    }
}

fn no_place(error: std::io::Error) -> QueryError {
    QueryError::new(format!("There is no place for a temporary file: {error}."))
}

/// Opens a file only to read from it.
pub(super) fn open_backup(path: &str) -> Result<Connection, QueryError> {
    if let Some(problem) = problem(path) {
        return Err(QueryError::new(problem));
    }
    let failed = |error| QueryError::new(connect_error(path, error).message);
    let open = |parameters: &str| {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let connection = Connection::open_with_flags(place::uri(path, parameters), flags)?;
        connection.query_row("select count(*) from sqlite_schema", [], |_| Ok(()))?;
        Ok(connection)
    };
    // One that was written with a log needs a file next to it, even for
    // reading. Where that can't be, there is no log that could be missed.
    open("").or_else(|error| {
        let log = format!("{path}-wal");
        match Path::new(&log).exists() {
            true => Err(failed(error)),
            false => open("immutable=1").map_err(failed),
        }
    })
}

/// Nothing is replaced by something broken.
fn check(source: &Connection, path: &str) -> Result<(), QueryError> {
    let found: String = source
        .query_row("pragma integrity_check(1)", [], |row| row.get(0))
        .map_err(query_error)?;
    match &*found {
        "ok" => Ok(()),
        problem => Err(QueryError::new(format!(
            "{path} is damaged, so nothing was restored: {problem}"
        ))),
    }
}

fn pages(
    from: &Connection,
    from_schema: &str,
    to: &mut Connection,
    to_schema: &str,
    shared: &Shared,
) -> Result<(), QueryError> {
    let backup = Backup::new_with_names(from, from_schema, to, to_schema).map_err(query_error)?;
    let mut waiting: Option<Instant> = None;
    loop {
        if shared.stop.load(Ordering::Acquire) {
            // Dropping it takes back what was written.
            return Err(QueryError::new(CANCELLED));
        }
        match backup.step(PAGES).map_err(query_error)? {
            StepResult::Done => return Ok(()),
            StepResult::More => waiting = None,
            // Somebody else writes. Where that is another program, the session
            // has waited already for as long as it should.
            state => {
                let since = waiting.get_or_insert_with(Instant::now);
                if state == StepResult::Busy || since.elapsed() >= PATIENCE {
                    return Err(QueryError::new(
                        "The database is locked by another program or session.",
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_written_as_they_are_read() {
        for (schema, file) in [("main", "/tmp/a.db"), ("my \"x\"", "/tmp/it's; a b.db")] {
            for direction in [Direction::Backup, Direction::Restore] {
                let copy = Copy {
                    direction,
                    schema: schema.into(),
                    file: file.into(),
                };
                assert_eq!(Copy::read(&copy.write()), Some(copy));
            }
        }
        for other in ["select 1", ".tables", ".backup", ".backup a 'b' c", ""] {
            assert_eq!(Copy::read(other), None);
        }
    }
}
