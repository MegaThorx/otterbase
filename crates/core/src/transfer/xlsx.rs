//! Excel files, written row by row.
//!
//! Excel keeps numbers as floating point with 15 digits. Whatever would
//! change that way is written as text instead.

use std::{
    collections::HashSet,
    fmt::Write as _,
    fs::File,
    io::{self, Write as _},
};

use jiff::civil::Date;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use super::{ErrorKind, JobError};
use crate::{Cell, Storage, TypeCategory, data::OutputColumn};

/// Excel's own limits.
pub(super) const MAX_ROWS: u64 = 1_048_576;
const MAX_COLUMNS: usize = 16_384;
const MAX_CELL: usize = 32_767;
const MAX_SHEET_NAME: usize = 31;

/// Rows whose text decides how wide the columns are.
const MEASURED_ROWS: u64 = 200;
const FLUSH_AT: usize = 256 * 1024;

const HEADER: usize = 1;
const DATE: usize = 2;
const DATE_TIME: usize = 3;
/// A number with one decimal. Those with more follow.
const DECIMALS: usize = 4;
const MAX_DECIMALS: usize = 15;

pub(super) struct Workbook {
    zip: ZipWriter<File>,
    names: Vec<String>,
    header: bool,
    dates: bool,
}

pub(super) struct Sheet {
    pub name: String,
    kinds: Vec<Kind>,
    columns: Vec<String>,
    out: String,
    /// Rows in the sheet, with the one for the names.
    rows: u64,
    widths: Vec<usize>,
    /// Set once the start of the sheet is written.
    started: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// With how many decimals it is shown.
    Number(usize),
    /// Any value is a floating point number already.
    Float,
    Boolean,
    Date,
    DateTime,
    Text,
}

fn failed(error: impl std::fmt::Display) -> JobError {
    JobError::new(
        ErrorKind::File,
        format!("The Excel file can't be written: {error}."),
    )
}

fn storage(error: zip::result::ZipError) -> JobError {
    match error {
        zip::result::ZipError::Io(error) => io_error(error),
        error => failed(error),
    }
}

fn io_error(error: io::Error) -> JobError {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            failed("there is no space left for the temporary file")
        }
        _ if error.to_string().contains("Large file") => failed(
            "a sheet has more than 4 GB, which Excel couldn't open either. Export fewer rows or \
             columns, or choose CSV",
        ),
        _ => failed(error),
    }
}

impl Workbook {
    pub fn new(file: File, header: bool, dates: bool) -> Self {
        Self {
            zip: ZipWriter::new(file),
            names: Vec::new(),
            header,
            dates,
        }
    }

    fn part(&mut self, name: &str) -> Result<(), JobError> {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        self.zip.start_file(name, options).map_err(storage)
    }

    /// Starts a sheet. Its name is changed to what Excel allows.
    pub fn sheet(&mut self, name: &str, columns: &[OutputColumn]) -> Result<Sheet, JobError> {
        if columns.len() > MAX_COLUMNS {
            return Err(JobError::data(format!(
                "Excel allows only {MAX_COLUMNS} columns."
            )));
        }
        let name = sheet_name(name, &self.names);
        self.names.push(name.clone());
        self.part(&format!("xl/worksheets/sheet{}.xml", self.names.len()))?;
        let mut sheet = Sheet {
            name,
            kinds: columns
                .iter()
                .map(|column| kind(column, self.dates))
                .collect(),
            columns: columns.iter().map(|column| column.name.clone()).collect(),
            out: String::new(),
            rows: 0,
            widths: vec![0; columns.len()],
            started: false,
        };
        if self.header {
            sheet.header()?;
        }
        Ok(sheet)
    }

    /// Adds a row. The caller starts another sheet once this one
    /// [is full](Sheet::is_full).
    pub fn row(&mut self, sheet: &mut Sheet, cells: &[Cell]) -> Result<(), JobError> {
        sheet.row(cells)?;
        if !sheet.started && sheet.rows > MEASURED_ROWS {
            self.start(sheet)?;
        }
        if sheet.started && sheet.out.len() >= FLUSH_AT {
            self.zip.write_all(sheet.out.as_bytes()).map_err(io_error)?;
            sheet.out.clear();
        }
        Ok(())
    }

    fn start(&mut self, sheet: &mut Sheet) -> Result<(), JobError> {
        sheet.started = true;
        let mut head = String::from(XML);
        head.push_str("<worksheet xmlns=\"");
        head.push_str(MAIN);
        head.push_str("\"><sheetViews><sheetView workbookViewId=\"0\"");
        if self.names.len() == 1 {
            head.push_str(" tabSelected=\"1\"");
        }
        head.push('>');
        if self.header {
            head.push_str(
                "<pane ySplit=\"1\" topLeftCell=\"A2\" activePane=\"bottomLeft\" state=\"frozen\"/>",
            );
        }
        head.push_str("</sheetView></sheetViews>");
        if !sheet.widths.is_empty() {
            head.push_str("<cols>");
            for (ix, width) in sheet.widths.iter().enumerate() {
                let ix = ix + 1;
                let width = (width + 2).clamp(8, 60);
                let _ = write!(
                    head,
                    "<col min=\"{ix}\" max=\"{ix}\" width=\"{width}\" customWidth=\"1\"/>"
                );
            }
            head.push_str("</cols>");
        }
        head.push_str("<sheetData>");
        self.zip.write_all(head.as_bytes()).map_err(io_error)
    }

    pub fn end(&mut self, mut sheet: Sheet) -> Result<(), JobError> {
        if !sheet.started {
            self.start(&mut sheet)?;
        }
        sheet.out.push_str("</sheetData>");
        if self.header && !sheet.columns.is_empty() {
            let mut last = String::new();
            column_name(&mut last, sheet.columns.len() - 1);
            let rows = sheet.rows;
            let _ = write!(sheet.out, "<autoFilter ref=\"A1:{last}{rows}\"/>");
        }
        sheet.out.push_str("</worksheet>");
        self.zip.write_all(sheet.out.as_bytes()).map_err(io_error)
    }

    pub fn finish(mut self) -> Result<File, JobError> {
        let count = self.names.len();
        let mut types = format!(
            "{XML}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
             <Default Extension=\"rels\" \
             ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
             <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
             <Override PartName=\"/xl/workbook.xml\" ContentType=\"{TYPE}.sheet.main+xml\"/>\
             <Override PartName=\"/xl/styles.xml\" ContentType=\"{TYPE}.styles+xml\"/>"
        );
        let mut book = format!("{XML}<workbook xmlns=\"{MAIN}\" xmlns:r=\"{RELATIONS}\"><sheets>");
        let mut relations = format!(
            "{XML}<Relationships xmlns=\"{PACKAGE}\"><Relationship Id=\"rId0\" \
             Type=\"{RELATIONS}/styles\" Target=\"styles.xml\"/>"
        );
        for (ix, name) in self.names.iter().enumerate() {
            let ix = ix + 1;
            let mut escaped = String::new();
            escape(&mut escaped, name);
            let _ = write!(
                types,
                "<Override PartName=\"/xl/worksheets/sheet{ix}.xml\" \
                 ContentType=\"{TYPE}.worksheet+xml\"/>"
            );
            let _ = write!(
                book,
                "<sheet name=\"{escaped}\" sheetId=\"{ix}\" r:id=\"rId{ix}\"/>"
            );
            let _ = write!(
                relations,
                "<Relationship Id=\"rId{ix}\" Type=\"{RELATIONS}/worksheet\" \
                 Target=\"worksheets/sheet{ix}.xml\"/>"
            );
        }
        debug_assert!(count > 0, "Excel refuses a file without sheets");
        types.push_str("</Types>");
        book.push_str("</sheets></workbook>");
        relations.push_str("</Relationships>");
        let root = format!(
            "{XML}<Relationships xmlns=\"{PACKAGE}\"><Relationship Id=\"rId1\" \
             Type=\"{RELATIONS}/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>"
        );
        for (name, text) in [
            ("[Content_Types].xml", types),
            ("_rels/.rels", root),
            ("xl/workbook.xml", book),
            ("xl/_rels/workbook.xml.rels", relations),
            ("xl/styles.xml", styles()),
        ] {
            self.part(name)?;
            self.zip.write_all(text.as_bytes()).map_err(io_error)?;
        }
        self.zip.finish().map_err(storage)
    }
}

const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml";
const RELATIONS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PACKAGE: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

fn styles() -> String {
    let mut formats = String::from(
        "<numFmt numFmtId=\"164\" formatCode=\"yyyy\\-mm\\-dd\"/>\
         <numFmt numFmtId=\"165\" formatCode=\"yyyy\\-mm\\-dd\\ hh:mm:ss\"/>",
    );
    let mut cells = String::from(
        "<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>\
         <xf numFmtId=\"0\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyFont=\"1\"/>",
    );
    let mut cell = |format: usize| {
        let _ = write!(
            cells,
            "<xf numFmtId=\"{format}\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" \
             applyNumberFormat=\"1\"/>"
        );
    };
    cell(164);
    cell(165);
    for decimals in 1..=MAX_DECIMALS {
        let zeros = "0".repeat(decimals);
        let id = 165 + decimals;
        let _ = write!(
            formats,
            "<numFmt numFmtId=\"{id}\" formatCode=\"0.{zeros}\"/>"
        );
        cell(id);
    }
    format!(
        "{XML}<styleSheet xmlns=\"{MAIN}\"><numFmts count=\"{}\">{formats}</numFmts>\
         <fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font>\
         <font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>\
         <fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill>\
         <fill><patternFill patternType=\"gray125\"/></fill></fills>\
         <borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
         <cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/>\
         </cellStyleXfs><cellXfs count=\"{}\">{cells}</cellXfs></styleSheet>",
        MAX_DECIMALS + 2,
        MAX_DECIMALS + DECIMALS,
    )
}

fn kind(column: &OutputColumn, dates: bool) -> Kind {
    let base = column
        .type_name
        .split('(')
        .next()
        .unwrap_or_default()
        .trim();
    match column.category {
        TypeCategory::Number => match base {
            "float4" | "float8" | "real" | "double precision" | "float" | "double" => Kind::Float,
            _ => {
                // `numeric(10,2)`
                let scale = column.type_name.split_once(',').map(|(_, scale)| scale);
                let scale = scale.and_then(|scale| scale.trim_end_matches(')').trim().parse().ok());
                Kind::Number(scale.unwrap_or(0).min(MAX_DECIMALS))
            }
        },
        TypeCategory::Boolean => Kind::Boolean,
        TypeCategory::DateTime if dates && base == "date" => Kind::Date,
        TypeCategory::DateTime
            if dates
                && matches!(
                    base,
                    "timestamp" | "timestamp without time zone" | "datetime"
                ) =>
        {
            Kind::DateTime
        }
        _ => Kind::Text,
    }
}

impl Sheet {
    pub fn is_full(&self) -> bool {
        self.rows >= MAX_ROWS
    }

    fn header(&mut self) -> Result<(), JobError> {
        let names = std::mem::take(&mut self.columns);
        self.rows += 1;
        self.out.push_str("<row r=\"1\">");
        for (ix, name) in names.iter().enumerate() {
            self.widths[ix] = name.chars().count();
            self.text(ix, name, HEADER, name)?;
        }
        self.out.push_str("</row>");
        self.columns = names;
        Ok(())
    }

    fn row(&mut self, cells: &[Cell]) -> Result<(), JobError> {
        self.rows += 1;
        let _ = write!(self.out, "<row r=\"{}\">", self.rows);
        for (ix, cell) in cells.iter().enumerate() {
            // NULL is a cell that isn't there. Empty text is one that is.
            let Some(text) = cell.text else { continue };
            if self.rows <= MEASURED_ROWS {
                let line = text.lines().next().unwrap_or_default();
                self.widths[ix] = self.widths[ix].max(line.chars().take(60).count());
            }
            // Where every value says what it is, the column only says how to show
            // numbers.
            let kind = match (cell.storage, self.kinds[ix]) {
                (Some(Storage::Real), Kind::Text) => Kind::Float,
                (Some(Storage::Integer), Kind::Text) => Kind::Number(0),
                (Some(Storage::Text | Storage::Blob | Storage::BrokenText), kind)
                    if !matches!(kind, Kind::Date | Kind::DateTime) =>
                {
                    Kind::Text
                }
                (Some(Storage::Integer | Storage::Real), Kind::Date | Kind::DateTime) => {
                    Kind::Number(0)
                }
                (_, kind) => kind,
            };
            match kind {
                Kind::Number(decimals) if keeps_its_value(text) => {
                    let style = if decimals == 0 {
                        0
                    } else {
                        DECIMALS + decimals - 1
                    };
                    self.value(ix, style, "", text);
                }
                Kind::Float if text.parse::<f64>().is_ok_and(f64::is_finite) => {
                    self.value(ix, 0, "", text);
                }
                Kind::Boolean if matches!(text, "t" | "true") => self.value(ix, 0, "b", "1"),
                Kind::Boolean if matches!(text, "f" | "false") => self.value(ix, 0, "b", "0"),
                kind @ (Kind::Date | Kind::DateTime) => match serial(text) {
                    Some(serial) => {
                        let style = if kind == Kind::Date { DATE } else { DATE_TIME };
                        self.value(ix, style, "", &serial);
                    }
                    None => self.cell_text(ix, text)?,
                },
                _ => self.cell_text(ix, text)?,
            }
        }
        self.out.push_str("</row>");
        Ok(())
    }

    fn cell_text(&mut self, ix: usize, text: &str) -> Result<(), JobError> {
        let name = self.columns.get(ix).cloned().unwrap_or_default();
        self.text(ix, text, 0, &name)
    }

    fn open(&mut self, ix: usize, style: usize, kind: &str) {
        self.out.push_str("<c r=\"");
        column_name(&mut self.out, ix);
        let _ = write!(self.out, "{}\"", self.rows);
        if style > 0 {
            let _ = write!(self.out, " s=\"{style}\"");
        }
        if !kind.is_empty() {
            let _ = write!(self.out, " t=\"{kind}\"");
        }
    }

    fn value(&mut self, ix: usize, style: usize, kind: &str, value: &str) {
        self.open(ix, style, kind);
        let _ = write!(self.out, "><v>{value}</v></c>");
    }

    fn text(&mut self, ix: usize, text: &str, style: usize, column: &str) -> Result<(), JobError> {
        if text.len() > MAX_CELL && text.encode_utf16().count() > MAX_CELL {
            return Err(JobError::data(format!(
                "A value of “{column}” in row {} has {} characters, but Excel allows only \
                 {MAX_CELL} in a cell. Leave the column out, or choose another format.",
                self.rows,
                text.chars().count(),
            )));
        }
        self.open(ix, style, "inlineStr");
        self.out.push_str("><is><t xml:space=\"preserve\">");
        escape(&mut self.out, text);
        self.out.push_str("</t></is></c>");
        Ok(())
    }
}

/// `A` to `Z`, then `AA`.
fn column_name(out: &mut String, ix: usize) {
    if ix >= 26 {
        column_name(out, ix / 26 - 1);
    }
    out.push(char::from(b'A' + (ix % 26) as u8));
}

/// Whether Excel's 15 digits hold the number, and it looks like one there.
fn keeps_its_value(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    let all_digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(whole) || !all_digits(fraction) {
        return false;
    }
    if whole.len() > 1 && whole.starts_with('0') {
        return false;
    }
    let significant =
        |digits: &mut dyn Iterator<Item = u8>| digits.skip_while(|digit| *digit == b'0').count();
    let fraction = match digits.contains('.') {
        true => fraction.trim_end_matches('0'),
        false => "",
    };
    significant(&mut whole.bytes().chain(fraction.bytes())) <= 15 && fraction.len() <= 300
}

/// Days since 1900 as Excel counts them. `None` if it doesn't know the day, or
/// would lose a part of the time.
fn serial(text: &str) -> Option<String> {
    let (date, time) = match text.split_once([' ', 'T']) {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    if date.len() != 10 {
        return None;
    }
    let date: Date = date.parse().ok()?;
    // Excel believes that 1900 was a leap year, so days before March differ.
    let first: Date = jiff::civil::date(1900, 3, 1);
    if date < first {
        return None;
    }
    let epoch = jiff::civil::date(1899, 12, 30);
    let days = i64::from(epoch.until(date).ok()?.get_days());
    let Some(time) = time else {
        return Some(days.to_string());
    };
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let fraction = fraction.trim_end_matches('0');
    let mut parts = clock.split(':').map(|part| match part.len() {
        2 => part.parse::<u32>().ok(),
        _ => None,
    });
    let (hours, minutes, seconds) = (parts.next()??, parts.next()??, parts.next()??);
    let is_time = hours < 24 && minutes < 60 && seconds < 60 && parts.next().is_none();
    if !is_time || fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let millis: u32 = format!("{fraction:0<3}").parse().ok()?;
    let millis = (hours * 3600 + minutes * 60 + seconds) * 1000 + millis;
    Some(format!(
        "{}",
        days as f64 + f64::from(millis) / 86_400_000.0
    ))
}

/// XML can't hold most control characters, so Excel writes them as `_x0001_`,
/// and text that looks like that with an escaped `_`.
fn escape(out: &mut String, text: &str) {
    for (ix, c) in text.char_indices() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' => out.push(c),
            '\u{0}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {
                let _ = write!(out, "_x{:04X}_", c as u32);
            }
            '_' if looks_escaped(&text.as_bytes()[ix..]) => out.push_str("_x005F_"),
            c => out.push(c),
        }
    }
}

fn looks_escaped(text: &[u8]) -> bool {
    matches!(text, [b'_', b'x', digits @ ..]
        if digits.len() >= 5
            && digits[..4].iter().all(u8::is_ascii_hexdigit)
            && digits[4] == b'_')
}

/// A name Excel accepts and no other sheet has.
fn sheet_name(wanted: &str, taken: &[String]) -> String {
    let taken: HashSet<_> = taken.iter().map(|name| name.to_lowercase()).collect();
    let clean: String = wanted
        .chars()
        .map(|c| match c {
            '[' | ']' | ':' | '*' | '?' | '/' | '\\' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let clean = match clean.trim_matches('\'').trim() {
        // Excel keeps this name for itself.
        "" | "History" | "history" => "Sheet",
        name => name,
    };
    let cut = |name: &str, len: usize| {
        let mut left = len;
        let fits = |c: &char| {
            let len = c.len_utf16();
            let fits = left >= len;
            left = left.saturating_sub(len);
            fits
        };
        name.chars().take_while(fits).collect::<String>()
    };
    let mut name = cut(clean, MAX_SHEET_NAME);
    let mut number = 2;
    while taken.contains(&name.to_lowercase()) {
        let suffix = format!(" ({number})");
        name = cut(clean, MAX_SHEET_NAME - suffix.len()) + &suffix;
        number += 1;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_stay_numbers_only_if_exact() {
        for text in [
            "0",
            "-1",
            "1.50",
            "123456789012345",
            "0.000000000012345",
            "1000.000",
        ] {
            assert!(keeps_its_value(text), "{text}");
        }
        for text in [
            "",
            "007",
            "1234567890123456",
            "0.1234567890123456",
            "NaN",
            "1e5",
            "-",
            "1.",
        ] {
            assert!(!keeps_its_value(text), "{text}");
        }
        assert!(!keeps_its_value("9007199254740993"));
    }

    #[test]
    fn dates_as_excel_counts() {
        assert_eq!(serial("1900-03-01").as_deref(), Some("61"));
        assert_eq!(serial("2024-02-29").as_deref(), Some("45351"));
        assert_eq!(serial("2024-02-29 12:00:00").as_deref(), Some("45351.5"));
        for text in [
            "1900-02-28",
            "infinity",
            "0044-03-15 BC",
            "10000-01-01",
            "2024-02-29 12:00:00.000001",
            "2024-02-29 24:00:00",
            "02/29/2024",
        ] {
            assert_eq!(serial(text), None, "{text}");
        }
    }

    #[test]
    fn names_of_columns_and_sheets() {
        let name = |ix| {
            let mut out = String::new();
            column_name(&mut out, ix);
            out
        };
        assert_eq!(
            [name(0), name(25), name(26), name(701), name(702)],
            ["A", "Z", "AA", "ZZ", "AAA"]
        );
        assert_eq!(sheet_name("a/b:c", &[]), "a_b_c");
        assert_eq!(sheet_name("''", &[]), "Sheet");
        let long = "x".repeat(40);
        let first = sheet_name(&long, &[]);
        assert_eq!(first.len(), 31);
        let second = sheet_name(&long.to_uppercase(), &[first]);
        assert_eq!(second, format!("{} (2)", "X".repeat(27)));
    }

    #[test]
    fn escapes_what_xml_cannot_hold() {
        let mut out = String::new();
        escape(&mut out, "a\r\n\u{1}<&> _x000D_ _x00_ 🦦");
        assert_eq!(out, "a_x000D_\n_x0001_&lt;&amp;&gt; _x005F_x000D_ _x00_ 🦦");
    }
}
