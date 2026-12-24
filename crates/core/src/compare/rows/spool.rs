//! Differences on disk, as there can be more than fit into memory.

use std::{
    fs::File,
    io::{self, BufWriter, Read as _, Seek as _, SeekFrom, Write as _},
    sync::{Mutex, PoisonError},
};

use crate::{
    Storage, Stored,
    transfer::{ErrorKind, JobError},
};

/// What is different about a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowState {
    /// Only where it should be.
    Missing,
    /// On both sides, with other values.
    Different,
    /// Only where the changes go.
    Extra,
}

impl RowState {
    pub const ALL: [Self; 3] = [Self::Missing, Self::Different, Self::Extra];
}

/// A row that is not the same on both sides. The values are as each server
/// wrote them, in the order of [`Paired::columns`](super::Paired::columns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowDiff {
    pub state: RowState,
    /// Empty for [`RowState::Missing`].
    pub now: Vec<Option<Stored>>,
    /// Empty for [`RowState::Extra`].
    pub wanted: Vec<Option<Stored>>,
    /// For [`RowState::Different`], which columns are.
    pub changed: Vec<bool>,
}

impl RowDiff {
    /// What the two values of a column are, if they read the same but aren't.
    pub fn kinds(&self, column: usize) -> Option<[Option<&'static str>; 2]> {
        let value = |cells: &'_ [Option<Stored>]| cells.get(column)?.clone();
        let (now, wanted) = (value(&self.now)?, value(&self.wanted)?);
        let is_changed = self.changed.get(column) == Some(&true);
        let kind = |value: Stored| {
            value.storage.map(|storage| match storage {
                Storage::BrokenText => "invalid text",
                storage => storage.name(),
            })
        };
        (is_changed && now.text == wanted.text).then(|| [kind(now), kind(wanted)])
    }
}

fn failed(error: io::Error) -> JobError {
    JobError::new(
        ErrorKind::File,
        format!("The temporary file for the differences doesn't work: {error}."),
    )
}

fn temporary() -> Result<File, JobError> {
    // It has no name, so nobody else can open it, and it is gone with the
    // program whatever happens.
    tempfile::tempfile().map_err(failed)
}

/// Writes differences one after the other.
pub(super) struct Writer {
    rows: BufWriter<File>,
    /// Where each row starts: for all, and for each state.
    places: [BufWriter<File>; 4],
    counts: [u64; 4],
    at: u64,
    buffer: Vec<u8>,
}

/// For a value whose kind its column says.
const UNKNOWN: u8 = u8::MAX;

fn write_cells(cells: &[Option<Stored>], out: &mut Vec<u8>) {
    out.extend((cells.len() as u32).to_le_bytes());
    for cell in cells {
        match cell {
            Some(text) => {
                out.extend((text.len() as u32).to_le_bytes());
                out.push(text.storage.map_or(UNKNOWN, |storage| storage as u8));
                out.extend(text.as_bytes());
            }
            None => out.extend(u32::MAX.to_le_bytes()),
        }
    }
}

impl Writer {
    pub fn new() -> Result<Self, JobError> {
        let file = || temporary().map(BufWriter::new);
        Ok(Self {
            rows: file()?,
            places: [file()?, file()?, file()?, file()?],
            counts: [0; 4],
            at: 0,
            buffer: Vec::new(),
        })
    }

    pub fn add(&mut self, row: &RowDiff) -> Result<(), JobError> {
        self.buffer.clear();
        self.buffer.extend([0; 4]);
        self.buffer.push(row.state as u8);
        write_cells(&row.now, &mut self.buffer);
        write_cells(&row.wanted, &mut self.buffer);
        self.buffer
            .extend(row.changed.iter().map(|changed| u8::from(*changed)));
        let length = u32::try_from(self.buffer.len() - 4)
            .map_err(|_| JobError::data("A row is too large to be compared."))?;
        self.buffer[..4].copy_from_slice(&length.to_le_bytes());
        self.rows.write_all(&self.buffer).map_err(failed)?;
        for list in [0, 1 + row.state as usize] {
            let entry = [self.at.to_le_bytes(), self.counts[0].to_le_bytes()].concat();
            self.places[list].write_all(&entry).map_err(failed)?;
        }
        self.counts[0] += 1;
        self.counts[1 + row.state as usize] += 1;
        self.at += self.buffer.len() as u64;
        Ok(())
    }

    pub fn finish(self) -> Result<Spool, JobError> {
        let done = |file: BufWriter<File>| {
            file.into_inner()
                .map_err(|error| failed(error.into_error()))
        };
        let [all, missing, different, extra] = self.places;
        let places = [done(all)?, done(missing)?, done(different)?, done(extra)?];
        Ok(Spool {
            files: Mutex::new((done(self.rows)?, places)),
            counts: self.counts,
        })
    }
}

/// The differences of one table, in the order of its key.
#[derive(Debug)]
pub struct Spool {
    files: Mutex<(File, [File; 4])>,
    counts: [u64; 4],
}

struct Cells<'a>(&'a [u8]);

impl Cells<'_> {
    fn number(&mut self) -> Option<u32> {
        let (number, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*number))
    }

    fn list(&mut self) -> Option<Vec<Option<Stored>>> {
        let count = self.number()?;
        let cells = (0..count).map(|_| {
            let length = self.number()?;
            if length == u32::MAX {
                return Some(None);
            }
            let (kind, rest) = self.0.split_first()?;
            let storage = match *kind {
                UNKNOWN => None,
                kind => Some(Storage::read(kind)?),
            };
            let (text, rest) = rest.split_at_checked(length as usize)?;
            self.0 = rest;
            let text = String::from_utf8(text.to_vec()).ok()?;
            Some(Some(Stored { text, storage }))
        });
        cells.collect()
    }
}

impl Spool {
    /// Of one state, or all.
    pub fn count(&self, state: Option<RowState>) -> u64 {
        self.counts[state.map_or(0, |state| 1 + state as usize)]
    }

    /// Some rows of a state, or of all, each with its number among all.
    pub fn read(
        &self,
        state: Option<RowState>,
        start: u64,
        count: usize,
    ) -> Result<Vec<(u64, RowDiff)>, JobError> {
        let list = state.map_or(0, |state| 1 + state as usize);
        let count = (count as u64).min(self.counts[list].saturating_sub(start)) as usize;
        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let (rows, places) = &mut *files;
        let mut entries = vec![0; count * 16];
        places[list]
            .seek(SeekFrom::Start(start * 16))
            .map_err(failed)?;
        places[list].read_exact(&mut entries).map_err(failed)?;
        let broken = || JobError::data("The temporary file for the differences is damaged.");
        let mut found = Vec::with_capacity(count);
        let mut buffer = Vec::new();
        let mut position = None;
        let (numbers, _) = entries.as_chunks::<8>();
        for entry in numbers.as_chunks::<2>().0 {
            let [at, id] = entry.map(u64::from_le_bytes);
            if position != Some(at) {
                rows.seek(SeekFrom::Start(at)).map_err(failed)?;
            }
            let mut length = [0; 4];
            rows.read_exact(&mut length).map_err(failed)?;
            let length = u32::from_le_bytes(length) as usize;
            buffer.resize(length, 0);
            rows.read_exact(&mut buffer).map_err(failed)?;
            position = Some(at + 4 + length as u64);
            let (state, rest) = buffer.split_first().ok_or_else(broken)?;
            let mut cells = Cells(rest);
            let row = RowDiff {
                state: *RowState::ALL.get(*state as usize).ok_or_else(broken)?,
                now: cells.list().ok_or_else(broken)?,
                wanted: cells.list().ok_or_else(broken)?,
                changed: cells.0.iter().map(|changed| *changed == 1).collect(),
            };
            found.push((id, row));
        }
        Ok(found)
    }

    /// Every row of a state in turn, a few at a time.
    pub(super) fn each(
        &self,
        state: RowState,
        mut visit: impl FnMut(u64, RowDiff) -> Result<(), JobError>,
    ) -> Result<(), JobError> {
        const PIECE: usize = 500;
        let mut start = 0;
        while start < self.count(Some(state)) {
            for (id, row) in self.read(Some(state), start, PIECE)? {
                visit(id, row)?;
            }
            start += PIECE as u64;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_come_back_as_they_were() {
        let text = |text: &str| Some(Stored::from(text));
        let blob = || Some(Stored::new("0x00", Some(Storage::Blob)));
        let mut writer = Writer::new().unwrap();
        let rows: Vec<_> = (0..2000)
            .map(|ix| RowDiff {
                state: RowState::ALL[ix % 3],
                now: match ix % 3 {
                    0 => Vec::new(),
                    _ => vec![text(&ix.to_string()), None, text("ä\0\n")],
                },
                wanted: match ix % 3 {
                    2 => Vec::new(),
                    _ => vec![blob(), text(&"x".repeat(ix)), None],
                },
                changed: if ix % 3 == 1 {
                    vec![true, false, true]
                } else {
                    Vec::new()
                },
            })
            .collect();
        for row in &rows {
            writer.add(row).unwrap();
        }
        let spool = writer.finish().unwrap();
        assert_eq!(spool.count(None), 2000);
        assert_eq!(spool.count(Some(RowState::Missing)), 667);
        let all = spool.read(None, 0, 5000).unwrap();
        assert!(all.iter().map(|(_, row)| row).eq(&rows));
        let some = spool.read(Some(RowState::Different), 600, 100).unwrap();
        assert_eq!(some.len(), 67);
        assert_eq!(some[1].0, 601 * 3 + 1);
        assert_eq!(some[1].1, rows[601 * 3 + 1]);
        let mut seen = 0;
        spool
            .each(RowState::Extra, |id, row| {
                assert_eq!(rows[id as usize], row);
                seen += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, 666);
        assert!(spool.read(None, 3000, 5).unwrap().is_empty());
    }
}
