//! Rows that wait in a file for somebody to want them, so that nothing in the
//! database stays locked meanwhile.

use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufReader, BufWriter, Seek, SeekFrom, Write},
};

use crate::RowBatch;

/// The most that goes into one file.
const LIMIT: u64 = 256 << 20;

#[derive(Default)]
pub(super) struct Spool {
    file: Option<File>,
    /// Where each batch starts.
    starts: VecDeque<u64>,
    end: u64,
}

impl Spool {
    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    pub fn size(&self) -> u64 {
        self.end
    }

    pub fn is_full(&self) -> bool {
        self.end >= LIMIT
    }

    pub fn push(&mut self, batch: &RowBatch) -> io::Result<()> {
        let file = match &mut self.file {
            Some(file) => file,
            // It has no name, so it is gone when nobody uses it any more.
            none => none.insert(tempfile::tempfile()?),
        };
        file.seek(SeekFrom::Start(self.end))?;
        let mut out = BufWriter::new(&mut *file);
        batch.put_into(&mut out)?;
        out.flush()?;
        drop(out);
        self.starts.push_back(self.end);
        self.end = file.stream_position()?;
        Ok(())
    }

    pub fn pop(&mut self) -> io::Result<Option<RowBatch>> {
        let (Some(start), Some(file)) = (self.starts.pop_front(), &mut self.file) else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(start))?;
        RowBatch::take_from(&mut BufReader::new(file)).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_come_back_in_their_order() {
        let mut spool = Spool::default();
        let batch = |text: &str| RowBatch::from_rows(2, [[Some(text), None]]);
        let next = |spool: &mut Spool| {
            let batch = spool.pop().unwrap()?;
            batch.cell(0, 0).map(str::to_owned)
        };
        spool.push(&batch("a")).unwrap();
        spool.push(&batch("🦦")).unwrap();
        assert_eq!(next(&mut spool).as_deref(), Some("a"));
        spool.push(&batch("c")).unwrap();
        assert_eq!(next(&mut spool).as_deref(), Some("🦦"));
        assert_eq!(next(&mut spool).as_deref(), Some("c"));
        assert!(spool.is_empty() && next(&mut spool).is_none());
    }
}
