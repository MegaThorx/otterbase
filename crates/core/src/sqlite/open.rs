//! Opening files, and what every session sets up first.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rusqlite::{
    Connection, OpenFlags,
    functions::{Context, FunctionFlags},
    hooks::{AuthAction, AuthContext, Authorization},
    types::ValueRef,
};
use uuid::Uuid;

use super::{
    error::{connect_error, problem, query_error},
    place,
};
use crate::{ConnectError, ConnectErrorKind, ConnectionParams, QueryError};

/// In [`ConnectionParams::options`]: the name that the sessions of one
/// connection share a database in memory by. Never saved.
pub(super) const MEMORY_NAME: &str = "memory_name";

/// How SQLite calls the system's files. An attached file needs it spelled out
/// where the database itself is in memory.
#[cfg(windows)]
pub(super) const FILES: &str = "win32";
#[cfg(not(windows))]
pub(super) const FILES: &str = "unix";

/// What a session and whoever steers it both see.
#[derive(Default)]
pub(super) struct Shared {
    /// The user cancelled, so waiting for a lock ends too.
    pub stop: AtomicBool,
    /// The statement prepared last may give other rows the next time, even if
    /// nobody changes anything.
    pub is_volatile: AtomicBool,
    /// The statement prepared last attaches a file that isn't there, or that
    /// SQLite would replace with an empty database.
    pub bad_attach: AtomicBool,
}

/// Makes sure that a database in memory lives as long as this does, and
/// returns how to reach it.
pub(super) fn hold(
    params: &ConnectionParams,
) -> Option<(ConnectionParams, std::sync::Mutex<Connection>)> {
    if params.file != ConnectionParams::IN_MEMORY {
        return None;
    }
    let mut params = params.clone();
    let name = Uuid::new_v4().simple().to_string();
    params.options.insert(MEMORY_NAME.into(), name.clone());
    let connection = Connection::open_with_flags(memory_uri(&name), flags(false)).ok()?;
    // Nothing is there until the first read.
    let _ = connection.query_row("select count(*) from sqlite_schema", [], |_| Ok(()));
    Some((params, connection.into()))
}

fn memory_uri(name: &str) -> String {
    format!("file:/{name}?vfs=memdb")
}

/// Never with the flag to create files: a mistake in a path would leave an
/// empty one behind.
fn flags(read_only: bool) -> OpenFlags {
    let access = match read_only {
        true => OpenFlags::SQLITE_OPEN_READ_ONLY,
        false => OpenFlags::SQLITE_OPEN_READ_WRITE,
    };
    access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI
}

pub(super) fn open(
    params: &ConnectionParams,
    shared: &Arc<Shared>,
) -> Result<Connection, ConnectError> {
    let is_immutable = is_immutable(params);
    let is_memory = params.file == ConnectionParams::IN_MEMORY;
    let uri = match params.options.get(MEMORY_NAME) {
        _ if !is_memory && params.file.is_empty() => {
            return Err(ConnectError::invalid("Choose a file."));
        }
        Some(name) if is_memory => memory_uri(name),
        None if is_memory => ConnectionParams::IN_MEMORY.into(),
        _ => {
            if let Some(problem) = problem(&params.file) {
                return Err(ConnectError::new(ConnectErrorKind::Unreachable, problem));
            }
            place::uri(&params.file, if is_immutable { "immutable=1" } else { "" })
        }
    };
    // Nobody could ever write into a new database in memory.
    let read_only = params.read_only && !is_memory;
    let fail = |error| connect_error(&params.file, error);
    let mut connection =
        Connection::open_with_flags(uri, flags(read_only || is_immutable)).map_err(fail)?;
    set_up(&mut connection, params, shared, is_memory).map_err(fail)?;
    // SQLite only looks at the file now.
    connection
        .query_row("select count(*) from sqlite_schema", [], |_| Ok(()))
        .map_err(fail)?;
    for (name, file) in place::attached(params) {
        if let Some(problem) = problem(file) {
            let message = format!("The attached database {name} can't be opened. {problem}");
            return Err(ConnectError::new(ConnectErrorKind::Unreachable, message));
        }
        attach(&connection, name, file, params.read_only).map_err(|error| {
            let error = connect_error(file, error);
            let message = format!(
                "The attached database {name} can't be opened. {}",
                error.message
            );
            ConnectError::new(error.kind, message)
        })?;
    }
    if params.read_only {
        connection
            .pragma_update(None, "query_only", true)
            .map_err(fail)?;
    }
    Ok(connection)
}

/// Whether a file is a database, which leaves the locks alone that sessions of
/// this process may have on it.
///
/// Unix drops them all as soon as the process closes the file once, however it
/// was opened. SQLite keeps count and waits with closing. So nothing else may
/// ever open a file that could be a database.
pub(crate) fn is_database(path: &Path) -> bool {
    let is_file = std::fs::metadata(path).is_ok_and(|found| found.is_file() && found.len() > 0);
    let Some(text) = path.to_str().filter(|_| is_file) else {
        return false;
    };
    let Ok(path) = place::absolute(text) else {
        return false;
    };
    // Looks at nothing but this file, and makes none next to it.
    let uri = place::uri(&path, "immutable=1");
    let connection = Connection::open_with_flags(uri, flags(true));
    let version = connection
        .and_then(|open| open.query_row("pragma schema_version", [], |row| row.get::<_, i64>(0)));
    version.is_ok()
}

fn attach(
    connection: &Connection,
    name: &str,
    file: &str,
    read_only: bool,
) -> Result<(), rusqlite::Error> {
    let mode = if read_only { "ro" } else { "rw" };
    let uri = match file {
        ConnectionParams::IN_MEMORY => file.into(),
        file => place::uri(file, &format!("vfs={FILES}&mode={mode}")),
    };
    connection.execute("attach ?1 as ?2", [uri.as_str(), name])?;
    let schema = name.replace('"', "\"\"");
    let probe = format!("select count(*) from \"{schema}\".sqlite_schema");
    connection.query_row(&probe, [], |_| Ok(()))
}

fn set_up(
    connection: &mut Connection,
    params: &ConnectionParams,
    shared: &Arc<Shared>,
    is_memory: bool,
) -> Result<(), rusqlite::Error> {
    let limit = busy_timeout(params);
    connection.busy_handler(Some(wait_for_lock(limit, shared.clone())))?;
    connection.authorizer(Some(watch(shared.clone(), is_memory)))?;
    connection.pragma_update(None, "foreign_keys", checks_keys(params))?;
    add_regexp(connection)
}

/// Whether nobody changes the file, so that it is read without locks.
pub(super) fn is_immutable(params: &ConnectionParams) -> bool {
    let set = params.options.get(place::IMMUTABLE);
    set.is_some_and(|on| on == "true")
}

pub(super) fn busy_timeout(params: &ConnectionParams) -> Duration {
    let seconds = params.options.get(place::BUSY_TIMEOUT);
    let seconds = seconds.and_then(|seconds| seconds.parse().ok());
    Duration::from_secs(seconds.unwrap_or(place::DEFAULT_BUSY_TIMEOUT).into())
}

pub(super) fn checks_keys(params: &ConnectionParams) -> bool {
    let set = params.options.get(place::FOREIGN_KEYS);
    set.is_none_or(|on| on != "off")
}

/// SQLite's own way of waiting can't be interrupted.
fn wait_for_lock(limit: Duration, shared: Arc<Shared>) -> impl FnMut(i32) -> bool + Send {
    let mut since = Instant::now();
    move |tries| {
        if tries == 0 {
            since = Instant::now();
        }
        if shared.stop.load(Ordering::Acquire) || since.elapsed() >= limit {
            return false;
        }
        let pause = Duration::from_millis([1, 2, 5, 10, 20][tries.clamp(0, 4) as usize]);
        thread::sleep(pause);
        true
    }
}

/// Functions whose result depends on more than their arguments. Those for
/// dates only do if they are asked for the time now, which can be hidden in a
/// view.
const VOLATILE: [&str; 15] = [
    "random",
    "randomblob",
    "current_time",
    "current_date",
    "current_timestamp",
    "date",
    "time",
    "datetime",
    "julianday",
    "unixepoch",
    "strftime",
    "timediff",
    "changes",
    "total_changes",
    "last_insert_rowid",
];

/// Notes what a statement is about while SQLite reads it.
fn watch(
    shared: Arc<Shared>,
    is_memory: bool,
) -> impl for<'r> FnMut(AuthContext<'r>) -> Authorization + Send {
    move |context| {
        match context.action {
            AuthAction::Function { function_name } => {
                let is_volatile = VOLATILE
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(function_name));
                if is_volatile {
                    shared.is_volatile.store(true, Ordering::Release);
                }
            }
            // It would take the path for the name of another database in
            // memory, and what is written there would be gone.
            AuthAction::Attach { filename } if is_memory => {
                let is_clear = filename.is_empty()
                    || filename == ConnectionParams::IN_MEMORY
                    || filename.starts_with("file:") && filename.contains("vfs=");
                if !is_clear {
                    shared.bad_attach.store(true, Ordering::Release);
                    return Authorization::Deny;
                }
            }
            _ => {}
        }
        Authorization::Allow
    }
}

pub(super) fn bad_attach() -> QueryError {
    QueryError::new(format!(
        "From a database in memory, a file has to be attached with its whole address: attach \
         'file:/folder/name.db?vfs={FILES}' as name."
    ))
}

/// An empty database in memory that nobody else sees, with what sessions have.
pub(super) fn scratch() -> Result<Connection, rusqlite::Error> {
    let connection = Connection::open_in_memory()?;
    add_regexp(&connection)?;
    Ok(connection)
}

/// SQLite knows the operator `regexp`, but has no function behind it. Views
/// and triggers can't use this one, as they would break everywhere else.
fn add_regexp(connection: &Connection) -> Result<(), rusqlite::Error> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_DIRECTONLY;
    connection.create_scalar_function("regexp", 2, flags, |context: &mut Context<'_>| {
        let pattern = context.get_or_create_aux(0, |value| -> Result<_, rusqlite::Error> {
            let pattern = value.as_str().unwrap_or_default();
            regex::Regex::new(pattern).map_err(|error| {
                rusqlite::Error::UserFunctionError(format!("Invalid pattern: {error}").into())
            })
        })?;
        Ok(match context.get_raw(1) {
            ValueRef::Null => None,
            value => super::value::show(value).map(|(text, _)| pattern.is_match(&text)),
        })
    })
}

/// A new file with an empty database in it. Never replaces one.
pub(super) fn create(path: &str) -> Result<(), ConnectError> {
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path);
    match result {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(ConnectError::invalid(format!("{path} exists already.")));
        }
        Err(error) => {
            let message = format!("{path} can't be created: {error}");
            return Err(ConnectError::new(ConnectErrorKind::Unreachable, message));
        }
    }
    // Other programs only know an empty file as a database once it has a
    // header, which it gets with the first write.
    let write = || {
        let connection = Connection::open_with_flags(place::uri(path, ""), flags(false))?;
        connection.execute_batch(
            "begin immediate; pragma user_version = 1; pragma user_version = 0; commit",
        )
    };
    write().map_err(|error| {
        let _ = std::fs::remove_file(path);
        ConnectError::new(ConnectErrorKind::Unreachable, query_error(error).message)
    })
}
