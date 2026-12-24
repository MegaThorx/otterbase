use std::{
    io::{self, Read, Write},
    ops::Deref,
};

use serde::{Deserialize, Serialize};

/// What a value is, for databases where every row decides that anew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum Storage {
    Integer,
    Real,
    Text,
    /// Shown as `0x` and two digits for each byte.
    Blob,
    /// Text that isn't valid, shown the same way.
    BrokenText,
}

impl Storage {
    const ALL: [Self; 5] = [
        Self::Integer,
        Self::Real,
        Self::Text,
        Self::Blob,
        Self::BrokenText,
    ];

    /// The one that was written as this number.
    pub(crate) fn read(number: u8) -> Option<Self> {
        Self::ALL.get(usize::from(number)).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Integer => "integer",
            Self::Real => "real",
            Self::Text | Self::BrokenText => "text",
            Self::Blob => "blob",
        }
    }
}

/// A value with all it takes to write exactly the same one again.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Stored {
    pub text: String,
    /// `None` if the column says what it is.
    pub storage: Option<Storage>,
}

impl Stored {
    pub fn new(text: &str, storage: Option<Storage>) -> Self {
        Self {
            text: text.to_owned(),
            storage,
        }
    }
}

impl Deref for Stored {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<&str> for Stored {
    fn from(text: &str) -> Self {
        Self::new(text, None)
    }
}

impl From<String> for Stored {
    fn from(text: String) -> Self {
        Self {
            text,
            storage: None,
        }
    }
}

/// A value to write, and what it is if its column doesn't say so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cell<'a> {
    /// `None` for NULL.
    pub text: Option<&'a str>,
    pub storage: Option<Storage>,
}

impl Cell<'_> {
    pub fn is_number(self) -> bool {
        matches!(self.storage, Some(Storage::Integer | Storage::Real))
    }
}

impl<'a> From<Option<&'a str>> for Cell<'a> {
    fn from(text: Option<&'a str>) -> Self {
        Self {
            text,
            storage: None,
        }
    }
}

impl<'a> From<&'a Stored> for Cell<'a> {
    fn from(value: &'a Stored) -> Self {
        Self {
            text: Some(&value.text),
            storage: value.storage,
        }
    }
}

/// A block of result rows in one compact allocation.
///
/// Storing every cell as its own `String` would cost an allocation and at least
/// 24 bytes per cell. Here all text shares one buffer and each cell costs 4 bytes.
#[derive(Debug, Default)]
pub struct RowBatch {
    columns: usize,
    rows: usize,
    text: String,
    /// End of each cell in `text`. The top bit marks NULL.
    ends: Vec<u32>,
    /// A [`Storage`] for each cell, or empty if the columns say it all.
    storage: Vec<u8>,
}

const NULL_BIT: u32 = 1 << 31;

/// Offsets are 31 bits wide. No single Postgres value exceeds 1 GB, so a batch
/// closed at [`RowBatch::CLOSE_AT_BYTES`] can only overflow on an extreme row.
const MAX_TEXT: usize = NULL_BIT as usize - 1;

impl RowBatch {
    pub(crate) const CLOSE_AT_ROWS: usize = 2048;
    pub(crate) const CLOSE_AT_BYTES: usize = 1 << 20;

    pub(crate) fn new(columns: usize) -> Self {
        Self {
            columns,
            ..Self::default()
        }
    }

    /// A batch with these rows, up to the first that doesn't fit any more.
    pub fn from_rows<'a, R>(columns: usize, rows: impl IntoIterator<Item = R>) -> Self
    where
        R: IntoIterator<Item = Option<&'a str>>,
    {
        let mut batch = Self::new(columns);
        for row in rows {
            if !batch.push_row(row.into_iter()) {
                break;
            }
        }
        batch.finish()
    }

    /// The same with values that say what they are. Missing ones are NULL.
    pub fn from_stored(columns: usize, rows: &[Vec<Option<Stored>>]) -> Self {
        let values = || rows.iter().flatten().flatten();
        if values().all(|value| value.storage.is_none()) {
            let rows = rows
                .iter()
                .map(|row| (0..columns).map(|ix| Some(row.get(ix)?.as_ref()?.text.as_str())));
            return Self::from_rows(columns, rows);
        }
        let mut batch = Self::new(columns);
        for row in rows {
            let cells = (0..columns).map(|ix| {
                let value = row.get(ix)?.as_ref()?;
                Some((value.text.as_str(), value.storage.unwrap_or(Storage::Text)))
            });
            if !batch.push_stored(cells) {
                break;
            }
        }
        batch.finish()
    }

    /// Adds a row. Returns `false`, leaving the batch unchanged, if the row
    /// does not fit.
    pub(crate) fn push_row<'a>(&mut self, cells: impl Iterator<Item = Option<&'a str>>) -> bool {
        let (text_len, ends_len) = (self.text.len(), self.ends.len());
        for cell in cells {
            if let Some(cell) = cell {
                if self.text.len() + cell.len() > MAX_TEXT {
                    self.text.truncate(text_len);
                    self.ends.truncate(ends_len);
                    return false;
                }
                self.text.push_str(cell);
                self.ends.push(self.text.len() as u32);
            } else {
                self.ends.push(self.text.len() as u32 | NULL_BIT);
            }
        }
        debug_assert_eq!(self.ends.len() - ends_len, self.columns);
        self.rows += 1;
        true
    }

    /// The same for rows that say what each of their values is.
    pub(crate) fn push_stored<'a>(
        &mut self,
        cells: impl Iterator<Item = Option<(&'a str, Storage)>> + Clone,
    ) -> bool {
        let is_added = self.push_row(cells.clone().map(|cell| cell.map(|(text, _)| text)));
        if is_added {
            let storage =
                cells.map(|cell| cell.map_or(Storage::Text, |(_, storage)| storage) as u8);
            self.storage.extend(storage);
        }
        is_added
    }

    pub(crate) fn is_full(&self) -> bool {
        self.rows >= Self::CLOSE_AT_ROWS || self.text.len() >= Self::CLOSE_AT_BYTES
    }

    /// Releases spare capacity before the batch is kept for a long time.
    pub(crate) fn finish(mut self) -> Self {
        self.text.shrink_to_fit();
        self.ends.shrink_to_fit();
        self.storage.shrink_to_fit();
        self
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    /// The text of a cell, or `None` for NULL.
    ///
    /// # Panics
    /// If the row or column is out of range.
    pub fn cell(&self, row: usize, column: usize) -> Option<&str> {
        assert!(row < self.rows && column < self.columns);
        let ix = row * self.columns + column;
        let end = self.ends[ix];
        if end & NULL_BIT != 0 {
            return None;
        }
        let start = match ix {
            0 => 0,
            _ => self.ends[ix - 1] & !NULL_BIT,
        };
        Some(&self.text[start as usize..end as usize])
    }

    /// The same with what it takes to write exactly this value again.
    ///
    /// # Panics
    /// If the row or column is out of range.
    pub fn value(&self, row: usize, column: usize) -> Cell<'_> {
        Cell {
            text: self.cell(row, column),
            storage: self.storage(row, column),
        }
    }

    /// What a value is, if that isn't clear from its column. Means nothing for
    /// NULL.
    pub fn storage(&self, row: usize, column: usize) -> Option<Storage> {
        let storage = self.storage.get(row * self.columns + column)?;
        Storage::read(*storage)
    }

    /// Puts the batch away, for [`RowBatch::take_from`].
    pub(crate) fn put_into(&self, out: &mut impl Write) -> io::Result<()> {
        let sizes = [self.columns, self.rows, self.text.len(), self.ends.len()];
        for size in sizes.into_iter().chain([self.storage.len()]) {
            out.write_all(&(size as u64).to_le_bytes())?;
        }
        out.write_all(self.text.as_bytes())?;
        for end in &self.ends {
            out.write_all(&end.to_le_bytes())?;
        }
        out.write_all(&self.storage)
    }

    pub(crate) fn take_from(from: &mut impl Read) -> io::Result<Self> {
        let mut size = || {
            let mut bytes = [0; 8];
            from.read_exact(&mut bytes)?;
            Ok::<_, io::Error>(u64::from_le_bytes(bytes) as usize)
        };
        let (columns, rows, text, ends, storage) = (size()?, size()?, size()?, size()?, size()?);
        let mut read = |size: usize| {
            let mut bytes = vec![0; size];
            from.read_exact(&mut bytes).map(|()| bytes)
        };
        let text = String::from_utf8(read(text)?).map_err(io::Error::other)?;
        let ends = read(ends * 4)?;
        let ends = ends
            .as_chunks()
            .0
            .iter()
            .map(|end| u32::from_le_bytes(*end));
        Ok(Self {
            columns,
            rows,
            text,
            ends: ends.collect(),
            storage: read(storage)?,
        })
    }

    /// Bytes held by this batch.
    pub fn size_in_bytes(&self) -> usize {
        self.text.capacity() + self.ends.capacity() * size_of::<u32>() + self.storage.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_null_empty_and_unicode_apart() {
        let mut batch = RowBatch::new(3);
        assert!(batch.push_row([Some("a"), None, Some("")].into_iter()));
        assert!(batch.push_row([None, Some("žluťoučký 🦦"), None].into_iter()));
        let batch = batch.finish();
        assert_eq!(batch.rows(), 2);
        assert_eq!(batch.cell(0, 0), Some("a"));
        assert_eq!(batch.cell(0, 1), None);
        assert_eq!(batch.cell(0, 2), Some(""));
        assert_eq!(batch.cell(1, 0), None);
        assert_eq!(batch.cell(1, 1), Some("žluťoučký 🦦"));
        assert_eq!(batch.cell(1, 2), None);
    }

    #[test]
    fn knows_what_values_are() {
        let mut batch = RowBatch::new(2);
        let row = [Some(("1", Storage::Integer)), Some(("1", Storage::Text))];
        assert!(batch.push_stored(row.into_iter()));
        assert!(batch.push_stored([None, Some(("0x00", Storage::Blob))].into_iter()));
        let mut away = Vec::new();
        batch.put_into(&mut away).unwrap();
        let batch = RowBatch::take_from(&mut away.as_slice()).unwrap();
        assert_eq!(batch.cell(0, 0), batch.cell(0, 1));
        assert_eq!(batch.storage(0, 0), Some(Storage::Integer));
        assert_eq!(batch.storage(0, 1), Some(Storage::Text));
        assert_eq!(batch.storage(1, 1), Some(Storage::Blob));
        assert_eq!(batch.cell(1, 0), None);
        let plain = RowBatch::from_rows(1, [[Some("1")]]);
        assert_eq!(plain.storage(0, 0), None);
    }

    #[test]
    fn counts_rows_without_columns() {
        let mut batch = RowBatch::new(0);
        assert!(batch.push_row(std::iter::empty()));
        assert_eq!(batch.rows(), 1);
    }
}
