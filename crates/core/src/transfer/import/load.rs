//! Sends rows to a table as fast as the database allows, and finds those it
//! doesn't take.

use std::ops::Range;

use bytes::Bytes;

use crate::{
    Cell, CopyError, Dialect, QueryError, Session, Storage,
    catalog::ObjectName,
    dialect::{Merge, MergeSql, OnConflict},
    transfer::{Control, ErrorKind, JobError},
};

/// Rows in memory, all text in one piece.
pub struct Rows {
    columns: usize,
    text: String,
    /// The end of each value, and what it is. `None` for NULL.
    cells: Vec<(usize, Option<Kept>)>,
    /// Where each row stands in its file.
    lines: Vec<u64>,
}

/// What a value is, if that was known.
type Kept = Option<Storage>;

/// A batch this large is worth the way to the server and back.
const MAX_ROWS: usize = 20_000;
const MAX_TEXT: usize = 8 * 1024 * 1024;

impl Rows {
    pub fn new(columns: usize) -> Self {
        Self {
            columns,
            text: String::new(),
            cells: Vec::new(),
            lines: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_full(&self) -> bool {
        self.lines.len() >= MAX_ROWS || self.text.len() >= MAX_TEXT
    }

    pub fn cell(&mut self, value: Option<&str>) {
        self.stored_cell(value.into());
    }

    pub fn stored_cell(&mut self, value: Cell) {
        self.text.push_str(value.text.unwrap_or_default());
        let kept = value.text.map(|_| value.storage);
        self.cells.push((self.text.len(), kept));
    }

    pub fn end_row(&mut self, line: u64) {
        debug_assert_eq!(self.cells.len(), (self.lines.len() + 1) * self.columns);
        self.lines.push(line);
    }

    /// Takes back the cells of the row that isn't ended.
    pub fn discard_row(&mut self) {
        self.cells.truncate(self.lines.len() * self.columns);
        self.text
            .truncate(self.cells.last().map_or(0, |(end, _)| *end));
    }

    pub fn get(&self, row: usize, column: usize) -> Option<&str> {
        self.value(row, column).text
    }

    fn value(&self, row: usize, column: usize) -> Cell<'_> {
        let ix = row * self.columns + column;
        let start = ix.checked_sub(1).map_or(0, |ix| self.cells[ix].0);
        let (end, kept) = self.cells[ix];
        Cell {
            text: kept.map(|_| &self.text[start..end]),
            storage: kept.flatten(),
        }
    }

    fn clear(&mut self) {
        self.text.clear();
        self.cells.clear();
        self.lines.clear();
    }
}

/// A row the server didn't take.
pub struct Refused {
    /// Its place in the batch.
    pub row: usize,
    pub line: u64,
    pub error: String,
}

pub enum Conflict {
    Fail,
    Skip,
    Update(Vec<String>),
}

/// Where rows go.
pub struct Place {
    pub table: ObjectName,
    pub columns: Vec<String>,
    /// For databases that only insert.
    pub types: Vec<String>,
    pub on_conflict: Conflict,
    pub overrides_identity: bool,
    /// Rows can't be copied into the table directly.
    pub needs_insert: bool,
    /// The table can't take anything back, not even half a statement.
    pub is_final: bool,
    /// A row could be mistaken for another one because of a unique key that
    /// isn't the one asked for.
    pub is_ambiguous: bool,
}

pub struct Loader<'a> {
    session: &'a Session,
    control: &'a Control,
    dialect: &'static dyn Dialect,
    /// What takes the rows in bulk.
    copy: Option<String>,
    /// Set if they go through another table.
    merge: Option<MergeSql>,
    /// The start of an `INSERT`, if nothing better works.
    insert: String,
    /// What follows its values.
    ending: String,
    /// Changes one row at a time, and adds it if there is none.
    one_by_one: Option<OneByOne>,
    counts_all: bool,
    is_final: bool,
    types: Vec<String>,
    commits: bool,
    written: u64,
    skipped: u64,
    committed: u64,
}

struct OneByOne {
    /// Quoted.
    table: String,
    columns: Vec<String>,
    /// For each column, whether it finds the row.
    is_key: Vec<bool>,
}

/// Why rows weren't sent.
enum Failure {
    /// The server takes nothing in bulk.
    NoBulk(QueryError),
    /// Without some of them, it could work. The first bad one is known if the
    /// database says so.
    Rows(Option<usize>, QueryError),
    Job(JobError),
}

impl From<JobError> for Failure {
    fn from(error: JobError) -> Self {
        Self::Job(error)
    }
}

type OnRefused<'a> = dyn FnMut(Refused) -> Result<(), JobError> + 'a;

impl<'a> Loader<'a> {
    /// With `commits`, each batch is a transaction of its own. Otherwise one
    /// must be open already.
    pub fn new(
        session: &'a Session,
        control: &'a Control,
        place: Place,
        commits: bool,
    ) -> Result<Self, JobError> {
        let dialect = session.driver().dialect();
        let quote = |names: &[String]| -> Vec<String> {
            let names = names.iter();
            names.map(|name| dialect.quote_identifier(name)).collect()
        };
        let table = dialect.qualified_name(&place.table.schema, &place.table.name);
        let columns = quote(&place.columns);
        let key = match &place.on_conflict {
            Conflict::Update(key) => quote(key),
            _ => Vec::new(),
        };
        let on_conflict = match &place.on_conflict {
            Conflict::Fail => OnConflict::Fail,
            Conflict::Skip => OnConflict::Skip,
            Conflict::Update(_) => OnConflict::Update(&key),
        };
        let only_adds = on_conflict == OnConflict::Fail;
        let is_direct = only_adds && !place.needs_insert;
        let merge = Merge {
            table: &table,
            columns: &columns,
            on_conflict: on_conflict.clone(),
            overrides_identity: place.overrides_identity,
        };
        let merge = if is_direct {
            None
        } else {
            dialect.merge(&merge)
        };
        let ending = match &merge {
            Some(_) => None,
            None => dialect.insert_ending(&on_conflict, &columns),
        };
        if merge.is_none() && ending.is_none() && !only_adds {
            return Err(JobError::invalid(
                "Skipping or changing rows isn't supported for this database.",
            ));
        }
        let copy = match &merge {
            Some(merge) => dialect.bulk_load(&merge.table, &merge.columns),
            None if is_direct
                && !place.is_final
                && place.types.iter().all(|name| dialect.bulk_takes(name)) =>
            {
                dialect.bulk_load(&table, &columns)
            }
            None => None,
        };
        let is_key = columns.iter().map(|name| key.contains(name)).collect();
        let counts_all = matches!(place.on_conflict, Conflict::Update(_));
        let one_by_one = place.is_ambiguous.then(|| OneByOne {
            table: table.clone(),
            columns: columns.clone(),
            is_key,
        });
        let loader = Self {
            session,
            control,
            dialect,
            copy,
            merge,
            insert: format!(
                "{} {table} ({}) values ",
                match only_adds {
                    true => dialect.insert_into(),
                    false => "insert into",
                },
                columns.join(", ")
            ),
            ending: ending.unwrap_or_default(),
            one_by_one,
            counts_all,
            is_final: place.is_final,
            types: place.types,
            commits,
            written: 0,
            skipped: 0,
            committed: 0,
        };
        if let Some(merge) = &loader.merge {
            loader.run(&merge.create)?;
        }
        Ok(loader)
    }

    /// Rows added or changed.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Rows that were there already.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Rows that stay whatever happens now.
    pub fn committed(&self) -> u64 {
        self.committed
    }

    fn run(&self, sql: &str) -> Result<u64, JobError> {
        Ok(self.control.wait(self.session.fetch(sql))??.affected())
    }

    /// Sends the rows and forgets them. Those the server doesn't take are
    /// given to `refused`, which decides whether to go on.
    pub fn load(&mut self, rows: &mut Rows, refused: &mut OnRefused) -> Result<(), JobError> {
        if rows.len() == 0 {
            return Ok(());
        }
        if self.is_final {
            return self.load_for_good(rows, refused);
        }
        if self.commits {
            self.run(self.dialect.begin_writing())?;
        }
        // What isn't sent yet, with the first rows at the end.
        let mut parts = vec![Range {
            start: 0,
            end: rows.len(),
        }];
        while let Some(part) = parts.pop() {
            if part.is_empty() {
                continue;
            }
            let (bad, error) = match self.attempt(rows, part.clone()) {
                Ok(written) => {
                    self.written += written;
                    self.skipped += (part.len() as u64).saturating_sub(written);
                    continue;
                }
                Err(Failure::Job(error)) => return Err(error),
                Err(Failure::NoBulk(error)) => return Err(error.into()),
                Err(Failure::Rows(bad, error)) => (bad, error),
            };
            let bad = bad.filter(|bad| part.contains(bad));
            let Some(bad) = bad.or((part.len() == 1).then_some(part.start)) else {
                // Somewhere in there.
                let middle = part.start + part.len() / 2;
                parts.push(middle..part.end);
                parts.push(part.start..middle);
                continue;
            };
            refused(Refused {
                row: bad,
                line: rows.lines[bad],
                error: error.message,
            })?;
            parts.push(bad + 1..part.end);
            parts.push(part.start..bad);
        }
        if self.commits {
            self.run("commit")?;
            self.committed = self.written;
        }
        rows.clear();
        Ok(())
    }

    /// Without a way back, only single rows are all or nothing.
    fn load_for_good(&mut self, rows: &mut Rows, refused: &mut OnRefused) -> Result<(), JobError> {
        for row in 0..rows.len() {
            match self.send(rows, row..row + 1) {
                Ok(0) => self.skipped += 1,
                Ok(written) => self.written += written,
                Err(Failure::Job(error)) => return Err(error),
                Err(Failure::NoBulk(error)) => return Err(error.into()),
                Err(Failure::Rows(_, error)) => refused(Refused {
                    row,
                    line: rows.lines[row],
                    error: error.message,
                })?,
            }
            self.committed = self.written;
        }
        rows.clear();
        Ok(())
    }

    /// Sends some rows, all or none.
    fn attempt(&mut self, rows: &Rows, part: Range<usize>) -> Result<u64, Failure> {
        self.run("savepoint otterbase_batch")?;
        let sent = self.send(rows, part);
        match &sent {
            Ok(_) => self.run("release savepoint otterbase_batch")?,
            Err(Failure::Rows(..)) => self.run("rollback to savepoint otterbase_batch")?,
            Err(Failure::Job(_) | Failure::NoBulk(_)) => 0,
        };
        sent
    }

    fn failure(&self, mut error: CopyError, part: &Range<usize>) -> Failure {
        if self.session.is_closed() {
            return Failure::Job(JobError::new(ErrorKind::Connection, error.error.message));
        }
        if self.dialect.refuses_bulk(&error.error) {
            return Failure::NoBulk(error.error);
        }
        if !self.dialect.is_row_error(&error.error) {
            return Failure::Job(error.error.into());
        }
        if let Some((row, message)) = self.dialect.row_of(&error.error) {
            error.row = error.row.or(Some(row));
            error.error.message = message;
        }
        let bad = error.row.and_then(|row| usize::try_from(row).ok());
        let bad = bad.map(|row| part.start + row.saturating_sub(1));
        Failure::Rows(bad, error.error)
    }

    fn send(&mut self, rows: &Rows, part: Range<usize>) -> Result<u64, Failure> {
        let Some(copy) = &self.copy else {
            return match &self.one_by_one {
                Some(single) => self.send_singly(single, rows, part),
                None => self.send_inserts(rows, part),
            };
        };
        let copied = match self.send_copy(copy, rows, &part) {
            Err(Failure::NoBulk(_)) if self.merge.is_none() => {
                self.copy = None;
                return self.send(rows, part);
            }
            copied => copied?,
        };
        let Some(merge) = &self.merge else {
            return Ok(copied);
        };
        let merged = self.control.wait(self.session.fetch(&merge.merge))?;
        let merged = merged.map_err(|error| self.failure(error.into(), &part))?;
        self.run(&merge.clear)?;
        Ok(merged.affected())
    }

    fn send_copy(&self, copy: &str, rows: &Rows, part: &Range<usize>) -> Result<u64, Failure> {
        const PIECE: usize = 256 * 1024;
        let sender = self.session.copy_in(copy);
        let mut out = Vec::with_capacity(PIECE + 1024);
        for row in part.clone() {
            // The other table numbers its rows.
            let number = self.merge.is_some().then(|| row.to_string());
            let cells = (0..rows.columns).map(|column| rows.get(row, column));
            let cells: Vec<_> = cells.chain(number.as_deref().map(Some)).collect();
            self.dialect.bulk_row(&cells, &mut out);
            if out.len() >= PIECE {
                let piece = std::mem::replace(&mut out, Vec::with_capacity(PIECE + 1024));
                if !self.control.wait(sender.send(Bytes::from(piece)))? {
                    break;
                }
            }
        }
        self.control.wait(sender.send(Bytes::from(out)))?;
        let result = self.control.wait(sender.finish())?;
        result.map_err(|error| self.failure(error, part))
    }

    fn literal(&self, value: Cell, column: usize) -> String {
        let type_name = &self.types[column];
        match (value.text, value.storage) {
            (Some(text), Some(kind)) => self.dialect.stored_literal(type_name, text, kind),
            (Some(text), None) => self.dialect.literal(type_name, text),
            (None, _) => "null".into(),
        }
    }

    fn send_inserts(&self, rows: &Rows, part: Range<usize>) -> Result<u64, Failure> {
        const MAX_SQL: usize = 512 * 1024;
        let mut sql = self.insert.clone();
        let mut first = part.start;
        let mut written = 0;
        for row in part.clone() {
            let value = |column| self.literal(rows.value(row, column), column);
            let values: Vec<_> = (0..rows.columns).map(value).collect();
            sql.push_str(&format!("({})", values.join(", ")));
            if row + 1 < part.end && sql.len() < MAX_SQL {
                sql.push_str(", ");
                continue;
            }
            sql.push_str(&self.ending);
            let result = self.control.wait(self.session.fetch(&sql))?;
            let done = result.map_err(|error| self.failure(error.into(), &(first..part.end)))?;
            written += match self.counts_all {
                true => (row + 1 - first) as u64,
                false => done.affected(),
            };
            sql.truncate(self.insert.len());
            first = row + 1;
        }
        Ok(written)
    }

    fn send_singly(
        &self,
        single: &OneByOne,
        rows: &Rows,
        part: Range<usize>,
    ) -> Result<u64, Failure> {
        let OneByOne {
            table,
            columns,
            is_key,
        } = single;
        for row in part.clone() {
            let value = |column| self.literal(rows.value(row, column), column);
            let values: Vec<_> = (0..rows.columns).map(value).collect();
            let pairs = |of_key: bool| {
                let all = columns.iter().zip(&values).zip(is_key);
                let wanted = all.filter(move |(_, is_key)| **is_key == of_key);
                wanted.map(|((name, value), _)| format!("{name} = {value}"))
            };
            let found = pairs(true).collect::<Vec<_>>().join(" and ");
            let changed = pairs(false).collect::<Vec<_>>().join(", ");
            let mut statements = Vec::new();
            if !changed.is_empty() {
                statements.push(format!("update {table} set {changed} where {found}"));
            }
            statements.push(format!(
                "insert into {table} ({}) select {} from dual \
                 where not exists (select 1 from {table} where {found})",
                columns.join(", "),
                values.join(", ")
            ));
            for sql in statements {
                let result = self.control.wait(self.session.fetch(&sql))?;
                result.map_err(|error| self.failure(error.into(), &(row..row + 1)))?;
            }
        }
        Ok(part.len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_keep_nulls_and_forget_broken_rows() {
        let mut rows = Rows::new(2);
        rows.cell(Some("a"));
        rows.cell(None);
        rows.end_row(3);
        rows.cell(Some("broken"));
        rows.discard_row();
        rows.cell(Some(""));
        rows.cell(Some("é"));
        rows.end_row(9);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows.get(0, 0), rows.get(0, 1)), (Some("a"), None));
        assert_eq!((rows.get(1, 0), rows.get(1, 1)), (Some(""), Some("é")));
        assert_eq!(rows.lines, [3, 9]);
    }
}
