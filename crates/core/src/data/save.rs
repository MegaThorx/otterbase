use std::fmt;

use super::{Change, EditTarget};
use crate::{QueryError, Rows, Session, Stored, TransactionState, session::Exclusive};

/// A row after it was saved: what the server made of it, with defaults,
/// triggers, and computed columns applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedRow {
    /// One value for each of the expressions given to [`save`].
    Now(Vec<Option<Stored>>),
    Deleted,
    /// It was written but can't be read back, for example because a row
    /// policy hides it.
    Hidden,
}

/// Why nothing was saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    /// The server refused. `change` is the place of the change that failed,
    /// unless the trouble was with the transaction itself.
    Failed {
        change: Option<usize>,
        error: QueryError,
    },
    /// Rows aren't any more what they were when they were read.
    Conflicts(Vec<Conflict>),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed { error, .. } => error.fmt(f),
            Self::Conflicts(_) => f.write_str("Somebody else changed these rows meanwhile."),
        }
    }
}

impl std::error::Error for SaveError {}

/// A change that didn't fit the row any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// Its place in the list given to [`save`].
    pub change: usize,
    pub kind: ConflictKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictKind {
    /// The row is gone, or it has another key or address now.
    Gone,
    /// The row as it is now, with one value for each expression.
    Changed(Vec<Option<Stored>>),
    /// More than one row has this key.
    Several(usize),
}

const FAILED: &str = "The open transaction has failed. Roll it back, then save again.";

/// Writes changes, all or none.
///
/// Each update and delete has to find exactly one row that still has the
/// values the user saw. Otherwise everything is rolled back, and the error
/// lists every row for which that isn't so. If all goes well, the answer has
/// one entry per change, read again as `expressions` show it. Expressions are
/// SQL, such as those from [`TableQuery::expressions`](super::TableQuery::expressions).
///
/// Nothing else runs on the session meanwhile. If it is inside a transaction,
/// the changes become part of that and are only final once it is committed.
///
/// `settings` is what [`text_settings`] said when the rows were read. If the
/// session writes values differently now, nothing is sent.
///
/// `begin` is for committing by hand: it starts a transaction if none is open,
/// which stays open if all goes well.
///
/// Once started, this runs to its end even if nobody waits for it, so that a
/// transaction is never left open.
pub async fn save(
    session: &Session,
    target: &EditTarget,
    changes: Vec<Change>,
    expressions: Vec<String>,
    settings: Option<Vec<String>>,
    begin: Option<String>,
) -> Result<Vec<SavedRow>, SaveError> {
    let (tx, rx) = async_channel::bounded(1);
    let target = target.clone();
    let owned = session.clone();
    session.spawn(async move {
        let session = owned.exclusive().await;
        let mut work = Work {
            session,
            target,
            expressions,
        };
        let _ = tx.send(work.save(&changes, settings, begin).await).await;
    });
    let lost = || failed(None, QueryError::new("The connection was closed."));
    rx.recv().await.unwrap_or_else(|_| Err(lost()))
}

/// What to compare before text that was read is sent back.
pub async fn text_settings(session: &Session) -> Result<Vec<String>, QueryError> {
    match session.driver().dialect().text_settings() {
        Some(sql) => Ok(values(&session.fetch(sql).await?)),
        None => Ok(Vec::new()),
    }
}

fn values(rows: &Rows) -> Vec<String> {
    let columns = rows.columns().len();
    let first = rows.iter().next();
    first.map_or_else(Vec::new, |row| {
        (0..columns).map(|ix| row.text(ix).to_owned()).collect()
    })
}

fn failed(change: Option<usize>, error: QueryError) -> SaveError {
    SaveError::Failed { change, error }
}

struct Work {
    session: Exclusive,
    target: EditTarget,
    expressions: Vec<String>,
}

impl Work {
    async fn save(
        &mut self,
        changes: &[Change],
        settings: Option<Vec<String>>,
        begin: Option<String>,
    ) -> Result<Vec<SavedRow>, SaveError> {
        let dialect = self.session.dialect();
        // `begin` is only left if it is needed.
        let (own_transaction, begin) = match self.session.transaction() {
            TransactionState::None => (begin.is_none(), begin),
            TransactionState::Open => (false, None),
            TransactionState::Failed => return Err(failed(None, QueryError::new(FAILED))),
        };
        if let (Some(before), Some(sql)) = (settings, dialect.text_settings()) {
            let now = self.run(None, sql).await?;
            if values(&now) != before {
                return Err(failed(
                    None,
                    QueryError::new(
                        "The session's settings for dates or numbers changed since these rows \
                         were read. Load them again, then make your changes.",
                    ),
                ));
            }
        }
        if self.target.is_final && changes.len() > 1 {
            return Err(failed(
                None,
                QueryError::new(
                    "The storage engine of this table can't undo anything, so only one row can \
                     be saved at a time.",
                ),
            ));
        }
        let (start, finish, undo) = match own_transaction {
            true => (dialect.begin_writing(), "commit", "rollback"),
            false => (
                "savepoint otterbase_save",
                "release savepoint otterbase_save",
                "rollback to savepoint otterbase_save; release savepoint otterbase_save",
            ),
        };
        let undo = match &begin {
            Some(begin) => {
                self.run(None, begin).await?;
                "rollback"
            }
            None => undo,
        };
        self.run(None, start).await?;
        // Inside the user's own transaction this would outlast the saving,
        // unless there is a way to undo it.
        let restore = dialect.finish_saving();
        let prepare = dialect.prepare_saving();
        let prepare = prepare.filter(|_| own_transaction || restore.is_some());
        let mut result = match prepare {
            Some(sql) => self.run(None, sql).await.map(drop),
            None => Ok(()),
        };
        let mut saved = Vec::new();
        if result.is_ok() {
            match self.write(changes).await {
                Ok(rows) => saved = rows,
                Err(error) => result = Err(error),
            }
        }
        if result.is_ok()
            && let Err(error) = self.run(None, finish).await
        {
            // A deferred constraint can still fail here.
            result = Err(error);
        }
        if result.is_err() && self.session.transaction() != TransactionState::None {
            // If this fails, the connection is gone, and the server undoes
            // the changes by itself.
            let _ = self.session.fetch(undo).await;
        }
        if let Some(sql) = restore {
            let _ = self.session.fetch(sql).await;
        }
        result.map(|()| saved)
    }

    async fn write(&mut self, changes: &[Change]) -> Result<Vec<SavedRow>, SaveError> {
        let dialect = self.session.dialect();
        let mut conflicts = Vec::new();
        // `None` for a row that is gone, or one that nobody can tell.
        let mut places: Vec<Option<Vec<_>>> = Vec::new();
        for (ix, change) in changes.iter().enumerate() {
            let sql = self.target.statement(change, dialect);
            let rows = self.run(Some(ix), &sql).await?;
            let found = match change {
                Change::Update { .. } => dialect.found_rows(rows.affected(), rows.tag()),
                _ => rows.affected(),
            };
            if found != 1 {
                let kind = self.explain(ix, change, found).await?;
                conflicts.push(Conflict { change: ix, kind });
                continue;
            }
            let rows = match self.target.find_written(change, dialect) {
                _ if self.target.returns(dialect) => rows,
                Some(sql) => self.run(Some(ix), &sql).await?,
                None => Rows::default(),
            };
            let place = rows.iter().next().map(|row| {
                let columns = self.target.locator.columns().iter().enumerate();
                columns
                    .map(|(ix, name)| (name.clone(), row.stored(ix)))
                    .collect::<Vec<_>>()
            });
            places.push(place);
        }
        if !conflicts.is_empty() {
            return Err(SaveError::Conflicts(conflicts));
        }
        // Only now, because a change can alter the row of another one.
        let mut saved = Vec::new();
        for (ix, place) in places.into_iter().enumerate() {
            saved.push(match place {
                None if matches!(changes[ix], Change::Delete { .. }) => SavedRow::Deleted,
                None => SavedRow::Hidden,
                Some(place) => {
                    let sql = self.target.read_row(&self.expressions, &place, dialect);
                    let rows = self.run(Some(ix), &sql).await?;
                    match first(&rows) {
                        Some(row) if rows.len() == 1 => SavedRow::Now(row),
                        _ => SavedRow::Hidden,
                    }
                }
            });
        }
        Ok(saved)
    }

    /// Finds out why a change didn't hit exactly one row.
    async fn explain(
        &mut self,
        ix: usize,
        change: &Change,
        affected: u64,
    ) -> Result<ConflictKind, SaveError> {
        if affected > 1 {
            return Ok(ConflictKind::Several(affected as usize));
        }
        if let Change::Insert { .. } = change {
            return Err(failed(
                Some(ix),
                QueryError::new("The server didn't add the row. A trigger may have stopped it."),
            ));
        }
        let dialect = self.session.dialect();
        let sql = self
            .target
            .read_row(&self.expressions, change.locator(), dialect);
        let sql = sql + dialect.read_latest();
        let rows = self.run(Some(ix), &sql).await?;
        let Some(now) = first(&rows) else {
            return Ok(ConflictKind::Gone);
        };
        if rows.len() > 1 {
            return Ok(ConflictKind::Several(rows.len()));
        }
        // Without the comparisons it would have been found: is it really
        // different, or did the server just not do it?
        let untouched = Change::Delete {
            row: change.locator().to_vec(),
            compared: change.compared().to_vec(),
        };
        let condition = self.target.statement(&untouched, dialect);
        let sql = condition.replacen("delete from", "select 1 from", 1) + dialect.read_latest();
        if self.run(Some(ix), &sql).await?.len() == 1 {
            return Err(failed(
                Some(ix),
                QueryError::new(
                    "The server didn't change the row. A row policy or a trigger may have \
                     stopped it.",
                ),
            ));
        }
        Ok(ConflictKind::Changed(now))
    }

    async fn run(&mut self, change: Option<usize>, sql: &str) -> Result<Rows, SaveError> {
        let result = self.session.fetch(sql).await;
        result.map_err(|error| failed(change, error))
    }
}

fn first(rows: &Rows) -> Option<Vec<Option<Stored>>> {
    let row = rows.iter().next()?;
    Some((0..rows.columns().len()).map(|ix| row.stored(ix)).collect())
}
