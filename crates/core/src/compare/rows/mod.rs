//! Compares the rows of tables, and makes them the same.

pub(super) mod pair;
mod read;
mod script;
mod spool;
mod sync;

use std::{cmp::Ordering, sync::Arc};

pub(super) use pair::rows;
pub use pair::{Paired, PairedColumn, TablePair};
pub(super) use read::Stream;
use read::{Reader, Side, order};
pub use spool::{RowDiff, RowState, Spool};
pub(super) use sync::orphans;
pub use sync::{RowChoice, Sync, SyncOptions, Synced, TableSync};

use crate::{
    Connection, Session,
    catalog::ObjectName,
    compare::value::Value,
    data::TableDetails,
    dialect::Isolation,
    transfer::{Control, JobError, closed},
};

/// What is different between two tables.
#[derive(Debug, Clone)]
pub struct TableDiff {
    pub pair: Arc<Paired>,
    pub rows: Arc<Spool>,
    /// Rows on the side that can be changed.
    pub now: u64,
    pub wanted: u64,
    pub same: u64,
    /// For each column, how many values are written differently but mean the
    /// same.
    pub alike: Vec<u64>,
}

impl TableDiff {
    pub fn is_same(&self) -> bool {
        self.rows.count(None) == 0
    }

    /// What was taken for the same, and what wasn't compared.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = self.pair.notes.clone();
        for (column, count) in self.pair.columns.iter().zip(&self.alike) {
            if *count > 0 {
                let values = if *count == 1 { "value" } else { "values" };
                notes.push(format!(
                    "{count} {values} of {} are written differently but mean the same.",
                    column.now
                ));
            }
        }
        notes
    }
}

/// Two databases while tables of them are compared. All tables are seen as
/// they were at one moment, one for each side.
pub struct Comparison {
    now: Connection,
    wanted: Connection,
    sessions: Option<(Session, Session)>,
    key_bytes: u64,
}

pub(super) fn open(connection: &Connection, control: &Control) -> Result<Session, JobError> {
    let session = control.wait(connection.open_session().recv())?;
    Ok(session.map_err(|_| closed())??)
}

pub(super) fn describe(
    connection: &Connection,
    table: &ObjectName,
    control: &Control,
) -> Result<TableDetails, JobError> {
    let details = control.wait(connection.describe_table(table).recv())?;
    let details = details.map_err(|_| closed())??;
    details.ok_or_else(|| JobError::invalid(format!("There is no table {table}.")))
}

/// Makes a session write values in the way that [`Meaning`](super::Meaning)
/// reads them.
pub(super) fn prepare(
    session: &Session,
    key_bytes: u64,
    control: &Control,
) -> Result<(), JobError> {
    for sql in pair::rows(session.driver().dialect())?.settings(key_bytes) {
        control.wait(session.fetch(&sql))??;
    }
    Ok(())
}

impl Comparison {
    /// `now` is the side that can be changed.
    pub fn new(now: &Connection, wanted: &Connection) -> Self {
        Self {
            now: now.clone(),
            wanted: wanted.clone(),
            sessions: None,
            key_bytes: 0,
        }
    }

    /// Finds out about the columns of both tables.
    pub fn resolve(&self, pair: &TablePair, control: &Control) -> Result<Paired, JobError> {
        let now = describe(&self.now, &pair.now, control)?;
        let wanted = describe(&self.wanted, &pair.wanted, control)?;
        pair.resolve((&now, self.now.dialect()), (&wanted, self.wanted.dialect()))
    }

    fn sessions(
        &mut self,
        key_bytes: u64,
        control: &Control,
    ) -> Result<&(Session, Session), JobError> {
        let sessions = match self.sessions.take() {
            Some(sessions) => sessions,
            None => {
                let sessions = (open(&self.now, control)?, open(&self.wanted, control)?);
                for session in [&sessions.0, &sessions.1] {
                    prepare(session, key_bytes, control)?;
                    let begin = session.driver().dialect().begin(Isolation::RepeatableRead);
                    control.wait(session.fetch(&begin))??;
                }
                self.key_bytes = key_bytes;
                sessions
            }
        };
        if key_bytes > self.key_bytes {
            for session in [&sessions.0, &sessions.1] {
                prepare(session, key_bytes, control)?;
            }
            self.key_bytes = key_bytes;
        }
        Ok(self.sessions.insert(sessions))
    }

    /// Reads both tables once, side by side.
    pub fn compare(&mut self, pair: &TablePair, control: &Control) -> Result<TableDiff, JobError> {
        let paired = self.resolve(pair, control)?;
        let (now, wanted) = self.sessions(paired.key_bytes(), control)?;
        compare(paired, now, wanted, control).map_err(|error| error.during(&pair.now))
    }
}

pub(super) fn compare(
    pair: Paired,
    now: &Session,
    wanted: &Session,
    control: &Control,
) -> Result<TableDiff, JobError> {
    control.progress(|progress| {
        progress.step = pair.now.to_string();
        progress.rows = 0;
        progress.thousandths = None;
    });
    // A session can only read one of them at a time.
    let mut new = Reader::start(&pair, Side::Wanted, wanted, now.is(wanted), control)?;
    let mut old = Reader::start(&pair, Side::Now, now, false, control)?;
    let mut writer = spool::Writer::new()?;
    let mut alike = vec![0; pair.columns.len()];
    let (mut same, mut done) = (0, 0_u64);
    loop {
        let order = match (old.key(), new.key()) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(a), Some(b)) => order(&pair, a, b)
                .ok_or_else(|| JobError::data("These columns can't be sorted."))?,
        };
        match order {
            Ordering::Less => {
                writer.add(&RowDiff {
                    state: RowState::Extra,
                    now: old.cells(),
                    wanted: Vec::new(),
                    changed: Vec::new(),
                })?;
                old.next(control)?;
            }
            Ordering::Greater => {
                writer.add(&RowDiff {
                    state: RowState::Missing,
                    now: Vec::new(),
                    wanted: new.cells(),
                    changed: Vec::new(),
                })?;
                new.next(control)?;
            }
            Ordering::Equal => {
                let mut changed = Vec::new();
                for (ix, column) in pair.columns.iter().enumerate() {
                    let is_changed = match (old.cell(ix), new.cell(ix)) {
                        (a, b) if a == b => false,
                        (a, b) => match (Value::of(a), Value::of(b)) {
                            (Some(a), Some(b)) => {
                                let is_written_alike = a.text == b.text
                                    && (a.storage.is_none() || b.storage.is_none());
                                let is_same = column.meaning.same(a, b);
                                alike[ix] += u64::from(is_same && !is_written_alike);
                                !is_same
                            }
                            (a, b) => a.is_some() != b.is_some(),
                        },
                    };
                    if is_changed && changed.is_empty() {
                        changed = vec![false; pair.columns.len()];
                    }
                    if is_changed {
                        changed[ix] = true;
                    }
                }
                match changed.is_empty() {
                    true => same += 1,
                    false => writer.add(&RowDiff {
                        state: RowState::Different,
                        now: old.cells(),
                        wanted: new.cells(),
                        changed,
                    })?,
                }
                old.next(control)?;
                new.next(control)?;
            }
        }
        done += 1;
        if done.is_multiple_of(4096) {
            control.check()?;
            control.progress(|progress| progress.rows = done);
        }
    }
    control.progress(|progress| progress.rows = done);
    Ok(TableDiff {
        now: old.rows,
        wanted: new.rows,
        rows: Arc::new(writer.finish()?),
        same,
        alike,
        pair: Arc::new(pair),
    })
}
