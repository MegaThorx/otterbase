//! Reads rows from files, one at a time, whatever the format.

mod csv;
mod detect;
mod excel;
mod json;
#[cfg(test)]
mod noise_tests;
mod xml;

use std::{
    collections::{HashMap, HashSet},
    ops::ControlFlow,
    path::Path,
};

use serde::{Deserialize, Serialize};

pub use csv::{CsvInput, Encoding};
pub use detect::detect;
pub use excel::{ExcelInput, sheets};
pub use json::JsonInput;
pub use xml::{XmlInput, row_elements};

use super::JobError;

/// How to read a file. [`detect`] proposes one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputFormat {
    Csv(CsvInput),
    Excel(ExcelInput),
    Json(JsonInput),
    Xml(XmlInput),
}

impl InputFormat {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Csv(_) => "CSV",
            Self::Excel(_) => "Excel",
            Self::Json(_) => "JSON",
            Self::Xml(_) => "XML",
        }
    }
}

/// One row of a file, with all text in one buffer that is used again for the
/// next row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    /// The line it starts on, or its number in files without lines. From 1.
    pub line: u64,
    text: String,
    cells: Vec<Cell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    end: usize,
    kind: CellKind,
}

/// What the format says about a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellKind {
    /// There is none.
    Missing,
    /// Text that may stand for something else, such as NULL or a number.
    Plain,
    /// Certainly text, because it has quotes in a file where others don't.
    Quoted,
    /// Already in the form databases use.
    Exact,
}

impl Record {
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    pub fn get(&self, ix: usize) -> (&str, CellKind) {
        let Some(cell) = self.cells.get(ix) else {
            return ("", CellKind::Missing);
        };
        let start = match ix {
            0 => 0,
            ix => self.cells[ix - 1].end,
        };
        (&self.text[start..cell.end], cell.kind)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, CellKind)> {
        (0..self.len()).map(|ix| self.get(ix))
    }

    fn clear(&mut self) {
        self.text.clear();
        self.cells.clear();
    }

    /// Ends the value whose text was just added to the buffer.
    fn end_cell(&mut self, kind: CellKind) {
        self.cells.push(Cell {
            end: self.text.len(),
            kind,
        });
    }

    fn push(&mut self, text: &str, kind: CellKind) {
        self.text.push_str(text);
        self.end_cell(kind);
    }

    /// Fills up a row that ends early, as Excel's do.
    fn pad(&mut self, columns: usize) {
        while self.cells.len() < columns {
            self.end_cell(CellKind::Missing);
        }
    }
}

/// What a reader hands over.
#[derive(Debug)]
pub enum Item<'a> {
    /// The names of the columns. Always first, and only once.
    Columns(&'a [String]),
    Row(&'a Record),
    /// A row that can't be read, although those after it can.
    Bad {
        line: u64,
        reason: &'a str,
    },
}

pub type Each<'a> = dyn FnMut(Item) -> Result<ControlFlow<()>, JobError> + 'a;

/// What to know about a file besides its rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadReport {
    /// Fields that turned up too late to become a column, and how often.
    pub unknown_fields: Vec<(String, u64)>,
}

/// Reads the whole file, or until `each` breaks.
pub fn read(path: &Path, format: &InputFormat, each: &mut Each) -> Result<ReadReport, JobError> {
    read_counted(path, format, &mut |_| {}, each)
}

/// Also tells how far it is, in thousandths of the file.
pub(super) fn read_counted(
    path: &Path,
    format: &InputFormat,
    progress: &mut dyn FnMut(u16),
    each: &mut Each,
) -> Result<ReadReport, JobError> {
    match format {
        InputFormat::Excel(options) => excel::read(path, options, progress, each),
        InputFormat::Csv(options) => csv::read(path, options, progress, each),
        InputFormat::Json(options) => json::read(path, options, progress, each),
        InputFormat::Xml(options) => xml::read(path, options, progress, each),
    }
}

/// Tells progress now and then, because asking costs time as well.
struct Meter<'a> {
    input_size: u64,
    read: std::sync::Arc<std::sync::atomic::AtomicU64>,
    rows: u32,
    tell: &'a mut dyn FnMut(u16),
}

impl<'a> Meter<'a> {
    fn new(input: &super::file::Input, tell: &'a mut dyn FnMut(u16)) -> Self {
        Self {
            input_size: input.size,
            read: input.read.clone(),
            rows: 0,
            tell,
        }
    }

    fn row(&mut self) {
        self.rows = self.rows.wrapping_add(1);
        if self.rows.is_multiple_of(1024) && self.input_size > 0 {
            let read = self.read.load(std::sync::atomic::Ordering::Relaxed);
            (self.tell)((read.saturating_mul(1000) / self.input_size).min(1000) as u16);
        }
    }
}

/// Names for columns, none of them empty and each only once.
fn clean_names(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    let mut clean = Vec::new();
    for (ix, name) in names.into_iter().enumerate() {
        let name = match name.trim() {
            "" => format!("column_{}", ix + 1),
            name => name.to_owned(),
        };
        let mut unique = name.clone();
        let mut number = 2;
        while !used.insert(unique.clone()) {
            unique = format!("{name}_{number}");
            number += 1;
        }
        clean.push(unique);
    }
    clean
}

fn numbered(columns: usize) -> Vec<String> {
    (1..=columns).map(|ix| format!("column_{ix}")).collect()
}

/// Records in memory, of which the first ones decide on the columns.
struct Fields {
    names: Vec<String>,
    places: HashMap<String, usize>,
    unknown: HashMap<String, u64>,
    fixed: bool,
}

impl Fields {
    fn new() -> Self {
        Self {
            names: Vec::new(),
            places: HashMap::new(),
            unknown: HashMap::new(),
            fixed: false,
        }
    }

    /// The place of a field, or `None` if it came too late.
    fn place(&mut self, name: &str) -> Option<usize> {
        if let Some(place) = self.places.get(name) {
            return Some(*place);
        }
        if self.fixed {
            *self.unknown.entry(name.to_owned()).or_default() += 1;
            return None;
        }
        let place = self.names.len();
        self.names.push(name.to_owned());
        self.places.insert(name.to_owned(), place);
        Some(place)
    }

    fn report(self) -> ReadReport {
        let mut unknown_fields: Vec<_> = self.unknown.into_iter().collect();
        unknown_fields.sort();
        ReadReport { unknown_fields }
    }
}

/// A value and the column it belongs to.
type Placed = (usize, String, CellKind);

/// Rows of formats that name their fields. The first ones wait until all of
/// them have been searched for names.
struct Named<'a, 'e> {
    fields: Fields,
    waiting: Vec<(u64, Vec<Placed>)>,
    each: &'a mut Each<'e>,
    record: Record,
}

/// So many rows are searched for names.
const SEARCHED: usize = 1000;

impl<'a, 'e> Named<'a, 'e> {
    fn new(each: &'a mut Each<'e>) -> Self {
        Self {
            fields: Fields::new(),
            waiting: Vec::new(),
            each,
            record: Record::default(),
        }
    }

    fn row(
        &mut self,
        line: u64,
        values: Vec<(String, String, CellKind)>,
    ) -> Result<ControlFlow<()>, JobError> {
        let mut placed = Vec::with_capacity(values.len());
        for (name, value, kind) in values {
            if let Some(place) = self.fields.place(&name) {
                placed.push((place, value, kind));
            }
        }
        if !self.fields.fixed {
            self.waiting.push((line, placed));
            if self.waiting.len() < SEARCHED {
                return Ok(ControlFlow::Continue(()));
            }
            return self.release();
        }
        self.pass_on(line, placed)
    }

    fn pass_on(&mut self, line: u64, mut values: Vec<Placed>) -> Result<ControlFlow<()>, JobError> {
        self.record.clear();
        self.record.line = line;
        // A name that comes twice counts with its last value, as usual.
        values.sort_by_key(|(place, ..)| *place);
        let mut values = values.into_iter().peekable();
        while let Some((place, value, kind)) = values.next() {
            if values.peek().is_some_and(|(next, ..)| *next == place) {
                continue;
            }
            self.record.pad(place);
            self.record.push(&value, kind);
        }
        self.record.pad(self.fields.names.len());
        (self.each)(Item::Row(&self.record))
    }

    fn release(&mut self) -> Result<ControlFlow<()>, JobError> {
        if self.fields.fixed {
            return Ok(ControlFlow::Continue(()));
        }
        self.fields.fixed = true;
        if (self.each)(Item::Columns(&self.fields.names))?.is_break() {
            return Ok(ControlFlow::Break(()));
        }
        for (line, values) in std::mem::take(&mut self.waiting) {
            if self.pass_on(line, values)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }
}

/// The start of a file: its columns and some rows, for looking at it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sample {
    pub columns: Vec<String>,
    pub rows: Vec<Record>,
    /// Rows that can't be read, with their line.
    pub bad: Vec<(u64, String)>,
}

pub fn sample(path: &Path, format: &InputFormat, rows: usize) -> Result<Sample, JobError> {
    let mut sample = Sample::default();
    read(path, format, &mut |item| {
        match item {
            Item::Columns(columns) => sample.columns = columns.to_vec(),
            Item::Row(record) => sample.rows.push(record.clone()),
            Item::Bad { line, reason } => sample.bad.push((line, reason.to_owned())),
        }
        Ok(match sample.rows.len() + sample.bad.len() < rows {
            true => ControlFlow::Continue(()),
            false => ControlFlow::Break(()),
        })
    })?;
    Ok(sample)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Every row as text, with `None` for what is missing.
    pub fn rows(sample: &Sample) -> Vec<Vec<Option<&str>>> {
        let cell = |(text, kind)| (kind != CellKind::Missing).then_some(text);
        sample
            .rows
            .iter()
            .map(|row| row.iter().map(cell).collect())
            .collect()
    }

    pub fn sample_text(text: &[u8], format: &InputFormat) -> Result<Sample, JobError> {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), text).unwrap();
        sample(file.path(), format, usize::MAX)
    }

    #[test]
    fn names_are_unique_and_never_empty() {
        let names = ["a", "", "a", "a_2", "a"].map(str::to_owned);
        assert_eq!(clean_names(names), ["a", "column_2", "a_2", "a_2_2", "a_3"]);
    }
}
