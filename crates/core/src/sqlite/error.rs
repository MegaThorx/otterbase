//! What went wrong, in words that say what to do about it.

use std::path::Path;

use rusqlite::{Error, ErrorCode, ffi};

use super::dialect::{RULES, unquoted};
use crate::{
    ConnectError, ConnectErrorKind, QueryError,
    dialect::{TokenKind, tokens},
};

pub(super) const CANCELLED: &str = "Cancelled.";

/// The name SQLite gives a kind of error, such as `SQLITE_CONSTRAINT_UNIQUE`.
fn name(code: i32) -> Option<&'static str> {
    Some(match code {
        ffi::SQLITE_ERROR => "SQLITE_ERROR",
        ffi::SQLITE_PERM => "SQLITE_PERM",
        ffi::SQLITE_ABORT => "SQLITE_ABORT",
        ffi::SQLITE_BUSY => "SQLITE_BUSY",
        ffi::SQLITE_BUSY_SNAPSHOT => "SQLITE_BUSY_SNAPSHOT",
        ffi::SQLITE_LOCKED => "SQLITE_LOCKED",
        ffi::SQLITE_NOMEM => "SQLITE_NOMEM",
        ffi::SQLITE_READONLY => "SQLITE_READONLY",
        ffi::SQLITE_INTERRUPT => "SQLITE_INTERRUPT",
        ffi::SQLITE_CORRUPT => "SQLITE_CORRUPT",
        ffi::SQLITE_FULL => "SQLITE_FULL",
        ffi::SQLITE_CANTOPEN => "SQLITE_CANTOPEN",
        ffi::SQLITE_SCHEMA => "SQLITE_SCHEMA",
        ffi::SQLITE_TOOBIG => "SQLITE_TOOBIG",
        ffi::SQLITE_CONSTRAINT => "SQLITE_CONSTRAINT",
        ffi::SQLITE_CONSTRAINT_CHECK => "SQLITE_CONSTRAINT_CHECK",
        ffi::SQLITE_CONSTRAINT_FOREIGNKEY => "SQLITE_CONSTRAINT_FOREIGNKEY",
        ffi::SQLITE_CONSTRAINT_NOTNULL => "SQLITE_CONSTRAINT_NOTNULL",
        ffi::SQLITE_CONSTRAINT_PRIMARYKEY => "SQLITE_CONSTRAINT_PRIMARYKEY",
        ffi::SQLITE_CONSTRAINT_TRIGGER => "SQLITE_CONSTRAINT_TRIGGER",
        ffi::SQLITE_CONSTRAINT_UNIQUE => "SQLITE_CONSTRAINT_UNIQUE",
        ffi::SQLITE_CONSTRAINT_ROWID => "SQLITE_CONSTRAINT_ROWID",
        ffi::SQLITE_CONSTRAINT_DATATYPE => "SQLITE_CONSTRAINT_DATATYPE",
        ffi::SQLITE_MISMATCH => "SQLITE_MISMATCH",
        ffi::SQLITE_NOTADB => "SQLITE_NOTADB",
        _ if code & 0xff != code => return name(code & 0xff),
        ffi::SQLITE_IOERR => "SQLITE_IOERR",
        _ => return None,
    })
}

/// The same with a few words more where those of SQLite don't help.
pub(super) fn query_error(error: Error) -> QueryError {
    let (code, message, offset) = match error {
        Error::SqliteFailure(code, message) => (code, message, None),
        Error::SqlInputError {
            error, msg, offset, ..
        } => (error, Some(msg), usize::try_from(offset).ok()),
        other => return QueryError::new(other.to_string()),
    };
    let own = message.unwrap_or_else(|| ffi::code_to_str(code.extended_code).to_owned());
    let message = match code.code {
        ErrorCode::OperationInterrupted => CANCELLED.into(),
        ErrorCode::DatabaseBusy if code.extended_code == ffi::SQLITE_BUSY_SNAPSHOT => {
            "Somebody else changed the database since this transaction started, so it can't \
             change anything any more. Roll it back, then try again."
                .into()
        }
        ErrorCode::DatabaseBusy => {
            "The database is locked by another program or another tab with an open transaction."
                .into()
        }
        ErrorCode::ReadOnly => {
            "The database can't be written: it was opened read-only, or the file or its folder \
             is protected."
                .into()
        }
        ErrorCode::DiskFull => "The disk is full. Nothing of this statement was kept.".into(),
        ErrorCode::DatabaseCorrupt => format!(
            "The database file is damaged ({own}). Make a copy of the file before you do \
             anything else."
        ),
        ErrorCode::SystemIoFailure => {
            format!("The file couldn't be read or written ({own}). Is its disk still there?")
        }
        _ => own,
    };
    QueryError {
        message,
        code: name(code.extended_code).map(str::to_owned),
        offset,
        context: None,
    }
}

/// Finds the name that an error is about where SQLite doesn't say where it is,
/// which it only does for columns and functions.
pub(super) fn located(mut error: QueryError, sql: &str) -> QueryError {
    let unknown = [
        "no such table: ",
        "no such view: ",
        "no such index: ",
        "no such trigger: ",
    ];
    let named = unknown
        .iter()
        .find_map(|start| error.message.strip_prefix(start))
        .or_else(|| {
            error
                .message
                .strip_prefix("table ")?
                .split_once(" has ")
                .map(|(name, _)| name)
        })
        .or_else(|| {
            let name = error.message.strip_prefix("table ")?;
            name.strip_suffix(" already exists")
        });
    if let (None, Some(name)) = (error.offset, named) {
        let is_it = |text: &str| {
            let is_all = |name: &str| name.eq_ignore_ascii_case(text);
            is_all(name) || name.split_once('.').is_some_and(|(_, last)| is_all(last))
        };
        let place = tokens(sql, &RULES)
            .filter(|token| token.kind != TokenKind::Comment)
            .find(|token| is_it(&unquoted(&sql[token.range.clone()])));
        error.offset = place.map(|token| token.range.start);
    }
    error
}

/// Why a file can't be opened.
pub(super) fn connect_error(path: &str, error: Error) -> ConnectError {
    let code = error.sqlite_error().map(|error| error.code);
    let kind = ConnectErrorKind::Unreachable;
    match code {
        Some(ErrorCode::NotADatabase) => ConnectError::new(
            ConnectErrorKind::Refused,
            format!("{path} isn't an SQLite database, or it is encrypted."),
        ),
        Some(ErrorCode::CannotOpen | ErrorCode::ReadOnly) => {
            ConnectError::new(kind, cannot_open(path))
        }
        _ => ConnectError::new(kind, query_error(error).message),
    }
}

fn cannot_open(path: &str) -> String {
    if let Some(problem) = problem(path) {
        return problem;
    }
    format!(
        "{path} can't be opened. If it uses a write-ahead log, its folder has to be writable. \
         For a file that nobody changes, turn on “Nobody changes this file” in its options."
    )
}

/// What is wrong with a path, looking at the disk.
pub(super) fn problem(path: &str) -> Option<String> {
    let file = Path::new(path);
    match std::fs::metadata(file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(format!(
            "There is no file {path}. To make a new database, choose “New file” when you add a \
             connection."
        )),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            Some(format!("You don't have permission to read {path}."))
        }
        Err(error) => Some(format!("{path} can't be read: {error}")),
        Ok(found) if found.is_dir() => Some(format!("{path} is a folder.")),
        // Never by opening it: closing it again would drop the locks that all
        // sessions of this process have on it.
        Ok(_) => match may_read(file) {
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                Some(format!("You don't have permission to read {path}."))
            }
            Err(error) => Some(format!("{path} can't be read: {error}")),
            Ok(()) => None,
        },
    }
}

#[cfg(unix)]
fn may_read(file: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(file.as_os_str().as_bytes())?;
    // SAFETY: the path ends with a zero and lives until the call is over.
    match unsafe { libc::access(path.as_ptr(), libc::R_OK) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Only Unix ties locks to the process.
#[cfg(not(unix))]
fn may_read(file: &Path) -> std::io::Result<()> {
    std::fs::File::open(file).map(drop)
}
