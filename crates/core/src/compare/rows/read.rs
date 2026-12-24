//! Reads one side of a comparison, in the order of its key.

use std::{borrow::Cow, cmp::Ordering};

use super::pair::Paired;
use crate::{
    Dialect, Origin, Query, QueryEvent, Request, RowBatch, Session,
    catalog::ObjectName,
    compare::{
        dialect::RowDialect,
        value::{Meaning, Shape},
    },
    transfer::{Control, JobError, closed},
};

/// A query that is read row by row.
pub(in crate::compare) struct Stream {
    query: Query,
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
            query,
            batch: RowBatch::default(),
            row: 0,
            is_done: false,
        }
    }

    /// Goes to the next row. `false` if there is none.
    pub fn next(&mut self, control: &Control) -> Result<bool, JobError> {
        if self.row + 1 < self.batch.rows() {
            self.row += 1;
            return Ok(true);
        }
        while !self.is_done {
            match control.wait(self.query.events().recv())? {
                Ok(QueryEvent::Rows(batch)) if batch.rows() > 0 => {
                    (self.batch, self.row) = (batch, 0);
                    return Ok(true);
                }
                Ok(QueryEvent::Failed(error)) => return Err(error.into()),
                Ok(QueryEvent::Finished { .. }) => self.is_done = true,
                Ok(_) => {}
                Err(_) => return Err(closed()),
            }
        }
        (self.batch, self.row) = (RowBatch::default(), 0);
        Ok(false)
    }

    /// `None` for NULL, and if there is no row.
    pub fn cell(&self, column: usize) -> Option<&str> {
        if self.row >= self.batch.rows() {
            return None;
        }
        self.batch.cell(self.row, column)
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
    key: Option<Vec<Option<String>>>,
    before: Vec<Option<String>>,
    pub rows: u64,
}

/// `None` if they can't be put in order.
pub(super) fn order(pair: &Paired, a: &[Option<String>], b: &[Option<String>]) -> Option<Ordering> {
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
        control: &Control,
    ) -> Result<Self, JobError> {
        let dialect = session.driver().dialect();
        let rows = super::pair::rows(dialect)?;
        let mut reader = Self {
            pair,
            side,
            stream: Stream::start(session, pair.select(side, dialect, rows)),
            key: None,
            before: Vec::new(),
            rows: 0,
        };
        reader.next(control)?;
        Ok(reader)
    }

    pub fn key(&self) -> Option<&[Option<String>]> {
        self.key.as_deref()
    }

    pub fn cell(&self, column: usize) -> Option<&str> {
        self.stream.cell(column)
    }

    pub fn cells(&self) -> Vec<Option<String>> {
        let cells = 0..self.pair.columns.len();
        cells
            .map(|column| self.cell(column).map(str::to_owned))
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
            let text = self.stream.cell(ix)?;
            Some(column.meaning.canonical(text).into_owned())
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
pub(super) fn describe(pair: &Paired, side: Side, key: &[Option<String>]) -> String {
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
            Some(text) => text.as_str().into(),
        };
        format!("{name} = {value}")
    });
    parts.collect::<Vec<_>>().join(", ")
}
