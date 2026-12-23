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

    pub(crate) fn is_full(&self) -> bool {
        self.rows >= Self::CLOSE_AT_ROWS || self.text.len() >= Self::CLOSE_AT_BYTES
    }

    /// Releases spare capacity before the batch is kept for a long time.
    pub(crate) fn finish(mut self) -> Self {
        self.text.shrink_to_fit();
        self.ends.shrink_to_fit();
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

    /// Bytes held by this batch.
    pub fn size_in_bytes(&self) -> usize {
        self.text.capacity() + self.ends.capacity() * size_of::<u32>()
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
    fn counts_rows_without_columns() {
        let mut batch = RowBatch::new(0);
        assert!(batch.push_row(std::iter::empty()));
        assert_eq!(batch.rows(), 1);
    }
}
