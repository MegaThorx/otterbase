//! The thread that a session has for itself. SQLite blocks while it works, so
//! none of it may happen on the threads that others need.

use std::{
    cell::Cell,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::Ordering,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

use rusqlite::{Connection, InterruptHandle, Statement};
use tokio::sync::oneshot;

use super::{
    copy::Copy,
    dialect::SqliteDialect,
    error::{connect_error, located, query_error},
    open::{self, Shared},
    pipe::{Ended, Piece, Pipe, Waited},
    spool::Spool,
    value::show,
    watch::Own,
};
use crate::{
    ColumnInfo, ColumnSource, ConnectError, ConnectionParams, Dialect as _, QueryError, RowBatch,
    catalog::ObjectName,
    session::{Status, TransactionState},
};

/// How long rows may wait for a batch to fill.
const FLUSH_AFTER: Duration = Duration::from_millis(8);
/// How many steps of SQLite's machine pass between two looks at the clock.
const STEPS: i32 = 20_000;
/// How long a result may lock the file while nobody wants more of it.
const GRACE: Duration = Duration::from_millis(300);
/// How much is read ahead before the file is let go, at first.
const READ_AHEAD: u64 = 8 << 20;
/// A longer value isn't shown.
const LONGEST: usize = 500 << 20;

pub(super) enum Job {
    Run(String, Pipe),
    Examine(String, oneshot::Sender<Result<(), QueryError>>),
}

pub(super) struct Worker {
    pub jobs: Sender<Job>,
    pub interrupt: InterruptHandle,
    pub shared: Arc<Shared>,
    /// It was opened for writing, but the file or its folder is protected.
    pub is_protected: bool,
}

impl Worker {
    pub async fn start(
        params: ConnectionParams,
        status: Arc<Status>,
    ) -> Result<Self, ConnectError> {
        let (jobs, todo) = mpsc::channel();
        let (opened, is_open) = oneshot::channel();
        let shared = Arc::new(Shared::default());
        let work = {
            let shared = shared.clone();
            move || {
                // However it ends, even if it panics.
                let _closing = Closing(status.clone());
                let current = Arc::<Mutex<Option<Current>>>::default();
                let connection = open::open(&params, &shared).and_then(|mut connection| {
                    let handler = Some(flush_in_time(current.clone()));
                    let result = connection.progress_handler(STEPS, handler);
                    result.map_err(|error| connect_error(&params.file, error))?;
                    Ok(connection)
                });
                let connection = match connection {
                    Ok(connection) => connection,
                    Err(error) => return drop(opened.send(Err(error))),
                };
                let is_protected =
                    !params.read_only && connection.is_readonly("main").unwrap_or(false);
                let interrupt = connection.get_interrupt_handle();
                if opened.send(Ok((interrupt, is_protected))).is_err() {
                    return;
                }
                Thread {
                    connection,
                    shared: &shared,
                    status: &status,
                    writes: Cell::new(false),
                    own: Own::new(&params),
                    current,
                }
                .work(&todo);
            }
        };
        let failed = || ConnectError::unsupported("The system couldn't start another thread.");
        std::thread::Builder::new()
            .name("otterbase-sqlite".into())
            .spawn(work)
            .map_err(|_| failed())?;
        let (interrupt, is_protected) = is_open.await.map_err(|_| failed())??;
        Ok(Self {
            jobs,
            interrupt,
            shared,
            is_protected,
        })
    }
}

struct Closing(Arc<Status>);

impl Drop for Closing {
    fn drop(&mut self) {
        self.0.set_closed();
    }
}

/// Rows that wait for their batch to fill.
struct Current {
    batch: RowBatch,
    since: Instant,
    pipe: Arc<Pipe>,
    /// Others have to go first, or it isn't certain yet that they count.
    is_held: bool,
}

/// While SQLite looks for the next row, those found before don't have to wait.
fn flush_in_time(current: Arc<Mutex<Option<Current>>>) -> impl FnMut() -> bool + Send {
    move || {
        // The thread itself calls this, so nobody else holds the lock.
        if let Ok(mut current) = current.try_lock()
            && let Some(current) = current.as_mut()
            && !current.is_held
            && current.batch.rows() > 0
            && current.since.elapsed() >= FLUSH_AFTER
            && current.pipe.wait(Some(Duration::ZERO)) == Waited::Room
        {
            let batch = current.take();
            current.pipe.send(Piece::Rows(batch));
        }
        false
    }
}

impl Current {
    fn take(&mut self) -> RowBatch {
        let empty = RowBatch::new(self.batch.columns());
        self.since = Instant::now();
        std::mem::replace(&mut self.batch, empty).finish()
    }
}

/// Why reading rows ended.
enum End {
    /// There are no more.
    Done,
    /// Nobody wants more.
    Unwanted,
}

struct Thread<'a> {
    connection: Connection,
    shared: &'a Shared,
    status: &'a Status,
    /// The statement that runs can change something.
    writes: Cell<bool>,
    own: Own,
    current: Arc<Mutex<Option<Current>>>,
}

impl Thread<'_> {
    fn work(mut self, todo: &Receiver<Job>) {
        while let Ok(job) = todo.recv() {
            match job {
                Job::Run(sql, pipe) => {
                    let pipe = Arc::new(pipe);
                    let was_open = !self.connection.is_autocommit();
                    self.writes.set(false);
                    let result = match Copy::read(&sql) {
                        Some(copy) => {
                            self.writes.set(true);
                            self.own.changed();
                            let copied = copy.run(&mut self.connection, self.shared);
                            copied.map(|()| Ended {
                                rows: 0,
                                reads: false,
                                left: false,
                            })
                        }
                        None => self.run(&sql, &pipe),
                    };
                    if self.writes.get() || was_open && self.connection.is_autocommit() {
                        self.own.changed();
                    }
                    *self.lock() = None;
                    // An error can roll back the whole transaction, so only
                    // SQLite knows.
                    self.status
                        .set_transaction(match self.connection.is_autocommit() {
                            true => TransactionState::None,
                            false => TransactionState::Open,
                        });
                    pipe.send(Piece::Done(result));
                }
                Job::Examine(sql, answer) => {
                    let result = match Copy::read(&sql) {
                        Some(_) => Ok(()),
                        None => self.prepare(&sql).map(drop),
                    };
                    let _ = answer.send(result);
                }
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Current>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hold(&self, is_held: bool) {
        if let Some(current) = self.lock().as_mut() {
            current.is_held = is_held;
        }
    }

    fn prepare(&self, sql: &str) -> Result<Statement<'_>, QueryError> {
        self.shared.is_volatile.store(false, Ordering::Release);
        self.shared.bad_attach.store(false, Ordering::Release);
        self.connection.prepare(sql).map_err(|error| {
            match self.shared.bad_attach.load(Ordering::Acquire) {
                true => open::bad_attach(),
                false => located(query_error(error), sql),
            }
        })
    }

    fn run(&self, sql: &str, pipe: &Arc<Pipe>) -> Result<Ended, QueryError> {
        let changed_before = self.connection.total_changes();
        if sql.contains('\0') {
            // SQLite would stop reading there without a word.
            return Err(QueryError::new("The statement has a zero character in it."));
        }
        let mut statement = self.prepare(sql)?;
        if !statement.readonly() {
            self.writes.set(true);
            self.own.changed();
        }
        if statement.parameter_count() > 0 {
            // It would run with NULL in their place.
            let name = statement.parameter_name(1).unwrap_or("?");
            return Err(QueryError::new(format!(
                "The parameter {name} has no value."
            )));
        }
        if statement.column_count() == 0 {
            // It may still be a pragma that returns nothing.
            let mut rows = statement.raw_query();
            while rows.next().map_err(query_error)?.is_some() {}
            drop(rows);
            return Ok(Ended {
                rows: self.changed_since(changed_before),
                reads: false,
                left: false,
            });
        }
        pipe.send(Piece::Columns(columns(&statement)));
        *self.lock() = Some(Current {
            batch: RowBatch::new(statement.column_count()),
            since: Instant::now(),
            pipe: pipe.clone(),
            is_held: !statement.readonly(),
        });
        match statement.readonly() {
            true => self.read(&mut statement, pipe),
            false => self.write_and_return(&mut statement, pipe),
        }
    }

    fn changed_since(&self, before: u64) -> u64 {
        match self.connection.total_changes() == before {
            true => 0,
            // Without what triggers and foreign keys changed.
            false => self.connection.changes(),
        }
    }

    /// Everything has to be read before the change is kept, so that comes
    /// first, however few rows are wanted.
    fn write_and_return(
        &self,
        statement: &mut Statement<'_>,
        pipe: &Pipe,
    ) -> Result<Ended, QueryError> {
        let mut spool = Spool::default();
        let mut count = 0;
        let mut rows = statement.raw_query();
        while let Some(row) = rows.next().map_err(query_error)? {
            count += 1;
            // Taken out, so that nothing of it is sent before it is certain.
            if let Some(batch) = self.add(row, true)? {
                spool.push(&batch).map_err(no_space)?;
            }
        }
        drop(rows);
        if let Some(batch) = self.rest() {
            spool.push(&batch).map_err(no_space)?;
        }
        self.drain(&mut spool, pipe)?;
        Ok(Ended {
            rows: count,
            reads: false,
            left: false,
        })
    }

    fn read(&self, statement: &mut Statement<'_>, pipe: &Pipe) -> Result<Ended, QueryError> {
        let is_volatile = self.shared.is_volatile.load(Ordering::Acquire);
        let mut reading = Reading {
            count: 0,
            read_ahead: READ_AHEAD,
            versions: None,
            can_wait: self.connection.is_autocommit(),
        };
        let ended = |count, left| {
            Ok(Ended {
                rows: count,
                reads: true,
                left,
            })
        };
        loop {
            let mut spool = Spool::default();
            self.hold(false);
            let mut rows = statement.raw_query();
            if let Some(versions) = reading.versions.take() {
                // Stands where it stopped, unless somebody changed something.
                let mut skipped = 0;
                while skipped < reading.count && rows.next().map_err(query_error)?.is_some() {
                    skipped += 1;
                    if skipped == 1 && self.versions()? != versions {
                        return Err(changed());
                    }
                }
                if skipped < reading.count {
                    return Err(changed());
                }
            }
            let end = loop {
                let Some(row) = rows.next().map_err(query_error)? else {
                    break Some(End::Done);
                };
                reading.count += 1;
                let Some(batch) = self.add(row, !spool.is_empty())? else {
                    continue;
                };
                if spool.is_empty() {
                    match pipe.wait(reading.can_wait.then_some(GRACE)) {
                        Waited::Room => {
                            pipe.send(Piece::Rows(batch));
                            continue;
                        }
                        Waited::Closed => break Some(End::Unwanted),
                        Waited::TooLong => {}
                    }
                } else if pipe.wait(Some(Duration::ZERO)) == Waited::Closed {
                    break Some(End::Unwanted);
                }
                spool.push(&batch).map_err(no_space)?;
                self.hold(true);
                if spool.is_full() {
                    if !is_volatile {
                        reading.versions = Some(self.versions()?);
                        break None;
                    }
                    // It can't be asked again, and to end it here would lose
                    // rows. So the file stays locked for as long as it takes.
                    if let End::Unwanted = self.drain(&mut spool, pipe)? {
                        break Some(End::Unwanted);
                    }
                    spool = Spool::default();
                    self.hold(false);
                    reading.can_wait = false;
                } else if spool.size() >= reading.read_ahead && !is_volatile {
                    reading.versions = Some(self.versions()?);
                    break None;
                }
            };
            // This is what lets go of the file.
            drop(rows);
            match end {
                Some(End::Unwanted) => return ended(reading.count, true),
                Some(End::Done) => {
                    if let Some(batch) = self.rest() {
                        match spool.is_empty() {
                            true => _ = self.send(batch, pipe),
                            false => spool.push(&batch).map_err(no_space)?,
                        }
                    }
                    let end = self.drain(&mut spool, pipe)?;
                    return ended(reading.count, matches!(end, End::Unwanted));
                }
                None => {
                    if let End::Unwanted = self.drain(&mut spool, pipe)? {
                        return ended(reading.count, true);
                    }
                    reading.read_ahead *= 4;
                }
            }
        }
    }

    fn send(&self, batch: RowBatch, pipe: &Pipe) -> End {
        match pipe.wait(None) {
            Waited::Closed => End::Unwanted,
            _ => {
                pipe.send(Piece::Rows(batch));
                End::Done
            }
        }
    }

    /// Passes on what was put away.
    fn drain(&self, spool: &mut Spool, pipe: &Pipe) -> Result<End, QueryError> {
        while let Some(batch) = spool.pop().map_err(no_space)? {
            if let End::Unwanted = self.send(batch, pipe) {
                return Ok(End::Unwanted);
            }
        }
        Ok(End::Done)
    }

    /// Adds a row, and returns the batch once it should go. With `is_spooled`
    /// that is only when it is full.
    fn add(
        &self,
        row: &rusqlite::Row<'_>,
        is_spooled: bool,
    ) -> Result<Option<RowBatch>, QueryError> {
        let mut guard = self.lock();
        let Some(current) = guard.as_mut() else {
            return Ok(None);
        };
        let columns = current.batch.columns();
        let mut cells = Vec::with_capacity(columns);
        for ix in 0..columns {
            let value = row.get_ref(ix).map_err(query_error)?;
            let cell = show(value);
            if cell.as_ref().is_some_and(|(text, _)| text.len() > LONGEST) {
                return Err(QueryError::new(format!(
                    "Column {} has a value of more than {} MB, which is too much to show. Read \
                     a part of it with substr().",
                    ix + 1,
                    LONGEST >> 20
                )));
            }
            cells.push(cell);
        }
        if current.batch.rows() == 0 {
            current.since = Instant::now();
        }
        let cells = || {
            cells
                .iter()
                .map(|cell| cell.as_ref().map(|(text, storage)| (&**text, *storage)))
        };
        let mut full = None;
        if !current.batch.push_stored(cells()) {
            full = Some(current.take());
            if !current.batch.push_stored(cells()) {
                return Err(QueryError::new("A row is too large to show."));
            }
        }
        if full.is_none() {
            let is_due = !is_spooled && current.since.elapsed() >= FLUSH_AFTER;
            if current.batch.is_full() || is_due {
                full = Some(current.take());
            }
        }
        Ok(full)
    }

    fn rest(&self) -> Option<RowBatch> {
        let mut current = self.lock().take()?;
        (current.batch.rows() > 0).then(|| current.take())
    }

    /// Numbers that rise when somebody else changes one of the files.
    fn versions(&self) -> Result<Vec<(String, i64)>, QueryError> {
        let read = || {
            let mut statement = self.connection.prepare("pragma database_list")?;
            let names = statement.query_map([], |row| row.get::<_, String>(1))?;
            let names = names.collect::<Result<Vec<_>, _>>()?;
            let versions = names.into_iter().map(|name| {
                let version = self.connection.pragma_query_value(
                    Some(name.as_str()),
                    "data_version",
                    |row| row.get(0),
                )?;
                Ok((name, version))
            });
            versions.collect::<Result<Vec<_>, rusqlite::Error>>()
        };
        read().map_err(query_error)
    }
}

struct Reading {
    /// Rows read so far, over all attempts.
    count: u64,
    read_ahead: u64,
    /// Where the files stood when they were let go.
    versions: Option<Vec<(String, i64)>>,
    /// Outside of a transaction, nothing has to stay locked.
    can_wait: bool,
}

fn changed() -> QueryError {
    QueryError::new(
        "The database was changed while this result waited, so the rest of it can't be read any \
         more. Run it again.",
    )
}

fn no_space(error: std::io::Error) -> QueryError {
    QueryError::new(format!(
        "The rest of the result couldn't be kept in a temporary file: {error}"
    ))
}

fn columns(statement: &Statement<'_>) -> Vec<ColumnInfo> {
    let sources = statement.columns_with_metadata();
    let types = statement.columns();
    let types = types.map(|column| column.decl_type().unwrap_or_default().to_owned());
    sources
        .zip(types.collect::<Vec<_>>())
        .map(|(column, type_name)| {
            let source = match (
                column.database_name(),
                column.table_name(),
                column.origin_name(),
            ) {
                (Some(schema), Some(table), Some(name)) => Some(ColumnSource {
                    table_id: 0,
                    column_number: 0,
                    table: Some(ObjectName::new(schema, table)),
                    column: Some(name.to_owned()),
                }),
                _ => None,
            };
            ColumnInfo {
                name: column.name().to_owned(),
                type_id: 0,
                category: SqliteDialect.type_category(&type_name),
                type_name,
                source,
            }
        })
        .collect()
}
