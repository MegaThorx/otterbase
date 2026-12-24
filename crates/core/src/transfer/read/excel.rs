use std::{fs::File, io::BufReader, ops::ControlFlow, path::Path};

use calamine::{
    Data, DataRef, ExcelDateTime, Reader, Sheets, Xlsx, open_workbook, open_workbook_auto,
};
use serde::{Deserialize, Serialize};

use super::{CellKind, Each, Item, ReadReport, Record, clean_names, numbered};
use crate::transfer::JobError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExcelInput {
    /// `None` for the first one.
    pub sheet: Option<String>,
    pub header: bool,
    /// Rows to leave out at the start.
    pub skip_rows: u32,
}

impl Default for ExcelInput {
    fn default() -> Self {
        Self {
            sheet: None,
            header: true,
            skip_rows: 0,
        }
    }
}

fn unreadable(path: &Path, error: impl std::fmt::Display) -> JobError {
    JobError::data(format!(
        "{} isn't a readable Excel file: {error}.",
        path.display()
    ))
}

/// Checks first whether the file can be opened, because that error is clearer.
fn check(path: &Path) -> Result<(), JobError> {
    let error = |error| JobError::file(path, "read", &error);
    let metadata = File::open(path).map_err(error)?.metadata().map_err(error)?;
    match metadata.is_dir() {
        true => Err(error(std::io::ErrorKind::IsADirectory.into())),
        false => Ok(()),
    }
}

/// The names of the sheets in a file.
pub fn sheets(path: &Path) -> Result<Vec<String>, JobError> {
    check(path)?;
    let book = open_workbook_auto(path).map_err(|error| unreadable(path, error))?;
    Ok(book.sheet_names())
}

pub(super) fn read(
    path: &Path,
    options: &ExcelInput,
    progress: &mut dyn FnMut(u16),
    each: &mut Each,
) -> Result<ReadReport, JobError> {
    check(path)?;
    let mut rows = Rows {
        options,
        each,
        waiting: Vec::new(),
        row: Vec::new(),
        number: options.skip_rows,
        columns: None,
        record: Record::default(),
    };
    let failed = |error: &dyn std::fmt::Display| unreadable(path, error);
    let mut is_zip = [0; 2];
    let _ = std::io::Read::read(
        &mut File::open(path).map_err(|e| JobError::file(path, "read", &e))?,
        &mut is_zip,
    );
    let xlsx: Option<Xlsx<BufReader<File>>> = match &is_zip {
        b"PK" => open_workbook(path).ok(),
        _ => None,
    };
    let find = |names: Vec<String>| match &options.sheet {
        Some(sheet) if names.contains(sheet) => Ok(sheet.clone()),
        Some(sheet) => Err(JobError::invalid(format!("There is no sheet “{sheet}”."))),
        None => {
            let first = names.into_iter().next();
            first.ok_or_else(|| JobError::invalid("The file has no sheets."))
        }
    };
    if let Some(mut book) = xlsx {
        let sheet = find(book.sheet_names())?;
        // One cell after another, without the whole sheet in memory.
        let mut cells = book
            .worksheet_cells_reader(&sheet)
            .map_err(|e| failed(&e))?;
        let last_row = cells.dimensions().end.0;
        while let Some(cell) = cells.next_cell().map_err(|e| failed(&e))? {
            let (row, column) = cell.get_position();
            if last_row > 0 && row.is_multiple_of(1024) && column == 0 {
                progress((u64::from(row) * 1000 / u64::from(last_row)).min(1000) as u16);
            }
            if rows
                .cell(row, column, convert(cell.get_value()))?
                .is_break()
            {
                return Ok(ReadReport::default());
            }
        }
    } else {
        let mut book: Sheets<_> = open_workbook_auto(path).map_err(|e| failed(&e))?;
        let sheet = find(book.sheet_names())?;
        let range = book.worksheet_range(&sheet).map_err(|e| failed(&e))?;
        let (first_row, first_column) = range.start().unwrap_or_default();
        for (row, column, value) in range.cells() {
            let place = (row as u32 + first_row, column as u32 + first_column);
            if rows
                .cell(place.0, place.1, convert_owned(value))?
                .is_break()
            {
                return Ok(ReadReport::default());
            }
        }
    }
    rows.finish()?;
    Ok(ReadReport::default())
}

type Value = (String, CellKind);

/// So many rows are searched for how many columns there are.
const SEARCHED: usize = 1000;

struct Rows<'a, 'e> {
    options: &'a ExcelInput,
    each: &'a mut Each<'e>,
    waiting: Vec<(u32, Vec<(u32, Value)>)>,
    /// The cells of the row that is being read.
    row: Vec<(u32, Value)>,
    /// Its number, from 0.
    number: u32,
    /// The first column, and how many there are.
    columns: Option<(u32, usize)>,
    record: Record,
}

impl Rows<'_, '_> {
    fn cell(&mut self, row: u32, column: u32, value: Value) -> Result<ControlFlow<()>, JobError> {
        if row < self.options.skip_rows {
            return Ok(ControlFlow::Continue(()));
        }
        while self.number < row {
            if self.end_row()?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        self.row.push((column, value));
        Ok(ControlFlow::Continue(()))
    }

    fn end_row(&mut self) -> Result<ControlFlow<()>, JobError> {
        let (row, number) = (std::mem::take(&mut self.row), self.number);
        self.number += 1;
        // Space above the table.
        if self.columns.is_none() && self.waiting.is_empty() && row.is_empty() {
            return Ok(ControlFlow::Continue(()));
        }
        if self.columns.is_some() {
            return self.pass_on(number, row);
        }
        self.waiting.push((number, row));
        match self.waiting.len() < SEARCHED {
            true => Ok(ControlFlow::Continue(())),
            false => self.release(),
        }
    }

    fn release(&mut self) -> Result<ControlFlow<()>, JobError> {
        let mut waiting = std::mem::take(&mut self.waiting).into_iter();
        let used = waiting.as_slice().iter().flat_map(|(_, row)| row);
        let used = used.filter(|(_, (_, kind))| *kind != CellKind::Missing);
        let first = used.clone().map(|(column, _)| *column).min().unwrap_or(0);
        let last = used.map(|(column, _)| *column).max();
        let count = last.map_or(0, |last| (last - first) as usize + 1);
        self.columns = Some((first, count));
        let names = match self.options.header {
            true => {
                let mut names = vec![String::new(); count];
                for (column, (text, _)) in waiting.next().map(|(_, row)| row).unwrap_or_default() {
                    if let Some(name) = names.get_mut(column.wrapping_sub(first) as usize) {
                        *name = text;
                    }
                }
                clean_names(names)
            }
            false => numbered(count),
        };
        if (self.each)(Item::Columns(&names))?.is_break() {
            return Ok(ControlFlow::Break(()));
        }
        for (number, row) in waiting {
            if self.pass_on(number, row)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn pass_on(
        &mut self,
        number: u32,
        row: Vec<(u32, Value)>,
    ) -> Result<ControlFlow<()>, JobError> {
        let (first, count) = self.columns.unwrap_or_default();
        let line = u64::from(number) + 1;
        self.record.clear();
        self.record.line = line;
        for (column, (text, kind)) in row {
            let place = column.wrapping_sub(first) as usize;
            if place >= count {
                if kind == CellKind::Missing {
                    continue;
                }
                return (self.each)(Item::Bad {
                    line,
                    reason: "It has values outside of the columns.",
                });
            }
            self.record.pad(place);
            self.record.push(&text, kind);
        }
        self.record.pad(count);
        (self.each)(Item::Row(&self.record))
    }

    fn finish(&mut self) -> Result<(), JobError> {
        if !self.row.is_empty() && self.end_row()?.is_break() {
            return Ok(());
        }
        if self.columns.is_none() {
            let _ = self.release()?;
        }
        Ok(())
    }
}

fn convert(value: &DataRef) -> Value {
    match value {
        DataRef::Empty => (String::new(), CellKind::Missing),
        DataRef::String(text) => (text.clone(), CellKind::Quoted),
        DataRef::SharedString(text) => ((*text).to_owned(), CellKind::Quoted),
        DataRef::Int(number) => (number.to_string(), CellKind::Exact),
        DataRef::Float(number) => (float(*number), CellKind::Exact),
        DataRef::Bool(value) => (value.to_string(), CellKind::Exact),
        DataRef::DateTime(value) => (date_time(value), CellKind::Exact),
        DataRef::DateTimeIso(text) | DataRef::DurationIso(text) => (text.clone(), CellKind::Exact),
        // Such as #N/A, for which there is no value.
        DataRef::Error(_) => (String::new(), CellKind::Missing),
    }
}

fn convert_owned(value: &Data) -> Value {
    match value {
        Data::Empty | Data::Error(_) => (String::new(), CellKind::Missing),
        Data::String(text) => (text.clone(), CellKind::Quoted),
        Data::Int(number) => (number.to_string(), CellKind::Exact),
        Data::Float(number) => (float(*number), CellKind::Exact),
        Data::Bool(value) => (value.to_string(), CellKind::Exact),
        Data::DateTime(value) => (date_time(value), CellKind::Exact),
        Data::DateTimeIso(text) | Data::DurationIso(text) => (text.clone(), CellKind::Exact),
    }
}

/// The shortest text that is the same number.
fn float(number: f64) -> String {
    match number.abs() {
        size if size != 0.0 && !(1e-7..1e21).contains(&size) => format!("{number:e}"),
        _ => format!("{number}"),
    }
}

fn date_time(value: &ExcelDateTime) -> String {
    let days = value.as_f64();
    let clock = |millis: u64| {
        let (seconds, millis) = (millis / 1000, millis % 1000);
        let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
        let text = format!("{hours:02}:{minutes:02}:{:02}", seconds % 60);
        match millis {
            0 => text,
            millis => format!("{text}.{millis:03}"),
        }
    };
    let millis = (days * 86_400_000.0).round();
    // Without a day, it is a time or how long something takes.
    if value.is_duration() || (0.0..1.0).contains(&days) {
        let sign = if millis < 0.0 { "-" } else { "" };
        return format!("{sign}{}", clock(millis.abs() as u64));
    }
    let (year, month, day, ..) = value.to_ymd_hms_milli();
    let date = format!("{year:04}-{month:02}-{day:02}");
    match millis.rem_euclid(86_400_000.0) as u64 {
        0 => date,
        time => format!("{date} {}", clock(time)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_the_shortest_text() {
        assert_eq!(float(1.0), "1");
        assert_eq!(float(123456789012345.0), "123456789012345");
        assert_eq!(float(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(float(1e300), "1e300");
        assert_eq!(float(-0.5), "-0.5");
    }
}
