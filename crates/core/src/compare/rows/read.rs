//! Reads one side of a comparison, in the order of its key.

use std::{
    borrow::Cow,
    cmp::Ordering,
    fs::File,
    io::{self, BufReader, BufWriter, Seek as _},
};

use super::pair::Paired;
use crate::{
    Cell, Dialect, Origin, Query, QueryEvent, Request, RowBatch, Session, Stored,
    catalog::ObjectName,
    compare::{
        dialect::RowDialect,
        value::{Meaning, Shape, Value},
    },
    transfer::{Control, ErrorKind, JobError, closed},
};

enum Source {
    Query(Query),
    /// So many batches that are left in a file without a name.
    File(BufReader<File>, usize),
}

/// A query that is read row by row.
pub(in crate::compare) struct Stream {
    source: Source,
    batch: RowBatch,
    row: usize,
    is_done: bool,
}

impl Stream {
    pub fn start(session: &Session, sql: String) -> Self {
        let query = session.run(Request {
            sql,
            origin: Origin::App,
            page: usize::MAX,
            begin: None,
        });
        Self {
            source: Source::Query(query),
            batch: RowBatch::default(),
            row: 0,
            is_done: false,
        }
    }

    /// Reads everything at once and keeps it in a file, so that the session is
    /// free for something else. Before the first [`next`](Self::next).
    pub fn keep(mut self, control: &Control) -> Result<Self, JobError> {
        let failed = |error: io::Error| {
            JobError::new(
                ErrorKind::File,
                format!("The temporary file for the rows doesn't work: {error}."),
            )
        };
        let mut file = BufWriter::new(tempfile::tempfile().map_err(failed)?);
        let mut count = 0;
        while let Some(batch) = self.batch(control)? {
            batch.put_into(&mut file).map_err(failed)?;
            count += 1;
        }
        let mut file = file
            .into_inner()
            .map_err(|error| failed(error.into_error()))?;
        file.rewind().map_err(failed)?;
        self.source = Source::File(BufReader::new(file), count);
        self.is_done = false;
        Ok(self)
    }

    fn batch(&mut self, control: &Control) -> Result<Option<RowBatch>, JobError> {
        while !self.is_done {
            let query = match &mut self.source {
                Source::Query(query) => query,
                Source::File(_, 0) => break,
                Source::File(file, left) => {
                    *left -= 1;
                    let broken = |_| JobError::data("The temporary file for the rows is damaged.");
                    return RowBatch::take_from(file).map(Some).map_err(broken);
                }
            };
            match control.wait(query.events().recv())? {
                Ok(QueryEvent::Rows(batch)) if batch.rows() > 0 => return Ok(Some(batch)),
                Ok(QueryEvent::Failed(error)) => return Err(error.into()),
                Ok(QueryEvent::Finished { .. }) => self.is_done = true,
                Ok(_) => {}
                Err(_) => return Err(closed()),
            }
        }
        Ok(None)
    }

    /// Goes to the next row. `false` if there is none.
    pub fn next(&mut self, control: &Control) -> Result<bool, JobError> {
        if self.row + 1 < self.batch.rows() {
            self.row += 1;
            return Ok(true);
        }
        let batch = self.batch(control)?;
        let has_row = batch.is_some();
        (self.batch, self.row) = (batch.unwrap_or_default(), 0);
        Ok(has_row)
    }

    /// `None` for NULL, and if there is no row.
    pub fn cell(&self, column: usize) -> Option<&str> {
        self.value(column).text
    }

    /// The same with its kind, if the column doesn't say that.
    pub fn value(&self, column: usize) -> Cell<'_> {
        if self.row >= self.batch.rows() {
            return Cell::default();
        }
        match self.batch.cell(self.row, column) {
            None => Cell::default(),
            text => Cell {
                text,
                storage: self.batch.storage(self.row, column),
            },
        }
    }
}

/// One of the two sides of a pair.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Now,
    Wanted,
}

impl Paired {
    pub(super) fn table(&self, side: Side) -> &ObjectName {
        match side {
            Side::Now => &self.now,
            Side::Wanted => &self.wanted,
        }
    }

    /// The name and shape of each column on one side.
    pub(super) fn side(&self, side: Side) -> impl Iterator<Item = (&str, &Shape, Meaning)> {
        self.columns.iter().map(move |column| match side {
            Side::Now => (column.now.as_str(), &column.now_shape, column.meaning),
            Side::Wanted => (column.wanted.as_str(), &column.wanted_shape, column.meaning),
        })
    }

    /// Reads every row, sorted by the key.
    fn select(&self, side: Side, dialect: &dyn Dialect, rows: &dyn RowDialect) -> String {
        let table = self.table(side);
        let columns: Vec<_> = self.side(side).collect();
        let read = columns
            .iter()
            .map(|(name, shape, _)| rows.read(&dialect.quote_identifier(name), shape));
        let order = columns
            .iter()
            .zip(self.key())
            .flat_map(|((name, shape, meaning), column)| {
                let name = dialect.quote_identifier(name);
                // Servers disagree about where rows without a value go.
                let first = column.nullable.then(|| format!("{name} is null"));
                first
                    .into_iter()
                    .chain([rows.order(&name, shape, *meaning)])
            });
        format!(
            "select {} from {} order by {}",
            read.collect::<Vec<_>>().join(", "),
            dialect.qualified_name(&table.schema, &table.name),
            order.collect::<Vec<_>>().join(", ")
        )
    }
}

/// One side while it is read. It makes sure that rows come in the order that
/// the comparison relies on, and that no two have the same key.
pub(super) struct Reader<'a> {
    pair: &'a Paired,
    side: Side,
    stream: Stream,
    /// The key of the row that is up, if there is one.
    key: Option<Vec<Option<Stored>>>,
    before: Vec<Option<Stored>>,
    pub rows: u64,
}

/// `None` if they can't be put in order.
pub(super) fn order(pair: &Paired, a: &[Option<Stored>], b: &[Option<Stored>]) -> Option<Ordering> {
    for ((a, b), column) in a.iter().zip(b).zip(pair.key()) {
        let order = match (a, b) {
            (Some(a), Some(b)) => column.meaning.order(a, b)?,
            (a, b) => a.is_none().cmp(&b.is_none()),
        };
        if order != Ordering::Equal {
            return Some(order);
        }
    }
    Some(Ordering::Equal)
}

impl<'a> Reader<'a> {
    pub fn start(
        pair: &'a Paired,
        side: Side,
        session: &Session,
        is_kept: bool,
        control: &Control,
    ) -> Result<Self, JobError> {
        let dialect = session.driver().dialect();
        let rows = super::pair::rows(dialect)?;
        let mut stream = Stream::start(session, pair.select(side, dialect, rows));
        if is_kept {
            stream = stream.keep(control)?;
        }
        let mut reader = Self {
            pair,
            side,
            stream,
            key: None,
            before: Vec::new(),
            rows: 0,
        };
        reader.next(control)?;
        Ok(reader)
    }

    pub fn key(&self) -> Option<&[Option<Stored>]> {
        self.key.as_deref()
    }

    pub fn cell(&self, column: usize) -> Cell<'_> {
        self.stream.value(column)
    }

    pub fn cells(&self) -> Vec<Option<Stored>> {
        let cells = 0..self.pair.columns.len();
        cells
            .map(|column| {
                let cell = self.cell(column);
                Some(Stored::new(cell.text?, cell.storage))
            })
            .collect()
    }

    pub fn next(&mut self, control: &Control) -> Result<(), JobError> {
        let is_first = self.key.is_none();
        if let Some(key) = self.key.take() {
            self.before = key;
        }
        if !self.stream.next(control)? {
            return Ok(());
        }
        self.rows += 1;
        let key = self.pair.key().iter().enumerate().map(|(ix, column)| {
            let value = Value::of(self.stream.value(ix))?;
            Some(column.meaning.canonical(value).into_stored())
        });
        let key: Vec<_> = key.collect();
        if !is_first {
            let table = self.pair.table(self.side);
            match order(self.pair, &self.before, &key) {
                Some(Ordering::Less) => {}
                Some(Ordering::Equal) => {
                    return Err(JobError::data(format!(
                        "{table} has two rows with {}. Choose other columns that find a row.",
                        describe(self.pair, self.side, &key)
                    )));
                }
                // Going on would find differences that aren't there.
                _ => {
                    return Err(JobError::data(format!(
                        "{table} can't be compared by these columns: the server sorts {} in \
                         another way than Otterbase.",
                        describe(self.pair, self.side, &key)
                    )));
                }
            }
        }
        self.key = Some(key);
        Ok(())
    }
}

/// `id = 3, name = a` for a message.
pub(super) fn describe(pair: &Paired, side: Side, key: &[Option<Stored>]) -> String {
    let parts = pair.key().iter().zip(key).map(|(column, value)| {
        let name = match side {
            Side::Now => &column.now,
            Side::Wanted => &column.wanted,
        };
        let value: Cow<str> = match value {
            None => "NULL".into(),
            Some(text) if text.chars().count() > 60 => {
                format!("{}…", text.chars().take(60).collect::<String>()).into()
            }
            Some(text) => text.text.as_str().into(),
        };
        format!("{name} = {value}")
    });
    parts.collect::<Vec<_>>().join(", ")
}
