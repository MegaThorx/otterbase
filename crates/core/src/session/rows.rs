use std::str::FromStr;

use crate::{ColumnInfo, RowBatch, Stored};

/// A whole result, for the app's own small queries.
#[derive(Debug, Default)]
pub struct Rows {
    columns: Vec<ColumnInfo>,
    batches: Vec<RowBatch>,
    affected: u64,
    tag: Option<String>,
}

impl Rows {
    pub fn new(columns: Vec<ColumnInfo>) -> Self {
        Self {
            columns,
            batches: Vec::new(),
            affected: 0,
            tag: None,
        }
    }

    pub(super) fn finish(&mut self, affected: u64, tag: Option<String>) {
        (self.affected, self.tag) = (affected, tag);
    }

    /// What the server says the last statement did, if it says so.
    pub fn tag(&self) -> Option<&str> {
        self.tag.as_deref()
    }

    /// How many rows the last statement returned or changed.
    pub fn affected(&self) -> u64 {
        self.affected
    }

    pub fn into_batches(self) -> Vec<RowBatch> {
        self.batches
    }

    pub fn push(&mut self, batch: RowBatch) {
        self.batches.push(batch);
    }

    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }

    pub fn len(&self) -> usize {
        self.batches.iter().map(RowBatch::rows).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = Row<'_>> {
        self.batches
            .iter()
            .flat_map(|batch| (0..batch.rows()).map(move |row| Row { batch, row }))
    }
}

/// One row of [`Rows`]. A missing column reads as NULL.
#[derive(Clone, Copy)]
pub struct Row<'a> {
    batch: &'a RowBatch,
    row: usize,
}

impl<'a> Row<'a> {
    pub fn get(&self, column: usize) -> Option<&'a str> {
        (column < self.batch.columns())
            .then(|| self.batch.cell(self.row, column))
            .flatten()
    }

    /// The text of a cell, empty for NULL.
    pub fn text(&self, column: usize) -> &'a str {
        self.get(column).unwrap_or_default()
    }

    pub fn string(&self, column: usize) -> Option<String> {
        self.get(column).map(str::to_owned)
    }

    /// The same with its kind, to write it again.
    pub fn stored(&self, column: usize) -> Option<Stored> {
        let text = self.get(column)?;
        Some(Stored::new(text, self.batch.storage(self.row, column)))
    }

    /// `None` for NULL and for text that isn't a `T`.
    pub fn parse<T: FromStr>(&self, column: usize) -> Option<T> {
        self.get(column)?.parse().ok()
    }

    /// Reads the forms databases print booleans in.
    pub fn bool(&self, column: usize) -> bool {
        matches!(self.get(column), Some("t" | "true" | "1"))
    }
}
