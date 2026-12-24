use std::{
    io::{Read, Write},
    ops::ControlFlow,
    path::Path,
};

use encoding_rs::{CoderResult, Decoder};
use serde::{Deserialize, Serialize};

use super::{CellKind, Each, Item, Meter, ReadReport, Record, clean_names, numbered};
use crate::transfer::{JobError, open_input};

/// How the text of a file is encoded, by its name on the web, such as
/// `utf-8` or `windows-1252`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Encoding(pub String);

impl Default for Encoding {
    fn default() -> Self {
        Self("UTF-8".into())
    }
}

impl Encoding {
    /// Those offered first. Any other name works too.
    pub const COMMON: [&str; 10] = [
        "UTF-8",
        "windows-1252",
        "UTF-16LE",
        "UTF-16BE",
        "ISO-8859-2",
        "ISO-8859-15",
        "windows-1250",
        "windows-1251",
        "Shift_JIS",
        "GBK",
    ];

    pub(super) fn find(&self) -> Result<&'static encoding_rs::Encoding, JobError> {
        encoding_rs::Encoding::for_label(self.0.as_bytes())
            .ok_or_else(|| JobError::invalid(format!("There is no encoding “{}”.", self.0)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CsvInput {
    pub encoding: Encoding,
    pub delimiter: char,
    /// `None` if quotes are just text.
    pub quote: Option<char>,
    /// A backslash takes away the meaning of the character after it, as in
    /// files from MySQL.
    pub backslash: bool,
    /// The first row has the names of the columns.
    pub header: bool,
    /// Lines to leave out at the start.
    pub skip_lines: u64,
    /// Without quotes, any of these stands for NULL.
    pub nulls: Vec<String>,
}

impl Default for CsvInput {
    fn default() -> Self {
        Self {
            encoding: Encoding::default(),
            delimiter: ',',
            quote: Some('"'),
            backslash: false,
            header: true,
            skip_lines: 0,
            nulls: vec![String::new()],
        }
    }
}

const BUFFER: usize = 128 * 1024;

/// A value longer than this means that a quote was never closed.
const MAX_ROW: usize = 512 * 1024 * 1024;

/// Text from a file, in UTF-8.
pub(super) struct Text {
    reader: Box<dyn Read + Send>,
    decoder: Decoder,
    bytes: Vec<u8>,
    start: usize,
    end: usize,
    at_end: bool,
    /// The decoder has given its last text, and must not be asked again.
    is_done: bool,
    pub malformed: bool,
}

impl Text {
    pub fn new(reader: Box<dyn Read + Send>, encoding: &'static encoding_rs::Encoding) -> Self {
        Self {
            reader,
            // Also knows and drops the mark some files start with.
            decoder: encoding.new_decoder(),
            bytes: vec![0; BUFFER],
            start: 0,
            end: 0,
            at_end: false,
            is_done: false,
            malformed: false,
        }
    }

    fn encoding(&self) -> &'static str {
        self.decoder.encoding().name()
    }

    /// Adds more text. `false` at the end.
    pub fn more(&mut self, out: &mut String, path: &Path) -> Result<bool, JobError> {
        let before = out.len();
        while !self.is_done {
            if self.start == self.end && !self.at_end {
                let read = self.reader.read(&mut self.bytes);
                self.end = read.map_err(|error| JobError::file(path, "read", &error))?;
                self.start = 0;
                self.at_end = self.end == 0;
            }
            out.reserve(BUFFER.max((self.end - self.start) * 3) + 16);
            let bytes = &self.bytes[self.start..self.end];
            let (result, read, malformed) = self.decoder.decode_to_string(bytes, out, self.at_end);
            self.start += read;
            self.malformed |= malformed;
            self.is_done = self.at_end && result == CoderResult::InputEmpty;
            if out.len() > before {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Adapts [`Text`] for parsers that read bytes.
pub(super) struct Utf8<'p> {
    text: Text,
    path: &'p Path,
    buffer: String,
    at: usize,
}

impl<'p> Utf8<'p> {
    pub fn new(text: Text, path: &'p Path) -> Self {
        Self {
            text,
            path,
            buffer: String::new(),
            at: 0,
        }
    }
}

impl Read for Utf8<'_> {
    fn read(&mut self, mut out: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.buffer.len() {
            self.buffer.clear();
            self.at = 0;
            let more = self.text.more(&mut self.buffer, self.path);
            if !more.map_err(std::io::Error::other)? {
                return Ok(0);
            }
        }
        let written = out.write(&self.buffer.as_bytes()[self.at..])?;
        self.at += written;
        Ok(written)
    }
}

/// Finds rows in text that comes in pieces.
struct Parser {
    delimiter: u8,
    /// A delimiter that isn't a single byte is searched as text.
    long_delimiter: Option<String>,
    quote: Option<u8>,
    backslash: bool,
    nulls: Vec<String>,
}

enum Parsed {
    /// So many bytes were a row.
    Row(usize),
    /// The end of the row isn't there yet.
    Incomplete,
}

impl Parser {
    /// Reads the row at the start of `text`. `whole` says that nothing comes
    /// after it. Also counts the line breaks in it.
    fn row(
        &self,
        text: &str,
        whole: bool,
        record: &mut Record,
        lines: &mut u64,
        problem: &mut Option<&'static str>,
    ) -> Parsed {
        let bytes = text.as_bytes();
        let mut at = 0;
        *lines = 0;
        *problem = None;
        record.clear();
        loop {
            // The start of a field.
            let from = record.text.len();
            let quoted = self.quote.is_some() && bytes.get(at) == self.quote.as_ref();
            let mut escaped = false;
            if quoted {
                at += 1;
                let quote = self.quote.unwrap_or_default();
                loop {
                    let rest = &bytes[at..];
                    let next = rest.iter().position(|byte| {
                        *byte == quote || *byte == b'\n' || (self.backslash && *byte == b'\\')
                    });
                    let Some(next) = next else {
                        if !whole {
                            return Parsed::Incomplete;
                        }
                        record.text.push_str(&text[at..]);
                        *problem = Some("A quote is never closed.");
                        record.end_cell(CellKind::Quoted);
                        return Parsed::Row(bytes.len());
                    };
                    record.text.push_str(&text[at..at + next]);
                    at += next;
                    match bytes[at] {
                        b'\n' => {
                            *lines += 1;
                            record.text.push('\n');
                            at += 1;
                        }
                        b'\\' if self.backslash => {
                            let Some(c) = text[at + 1..].chars().next() else {
                                if whole {
                                    at += 1;
                                    continue;
                                }
                                return Parsed::Incomplete;
                            };
                            escaped = true;
                            *lines += u64::from(c == '\n');
                            unescape(&mut record.text, c);
                            at += 1 + c.len_utf8();
                        }
                        _ => {
                            // The next byte tells whether that was the end.
                            match bytes.get(at + 1) {
                                None if !whole => return Parsed::Incomplete,
                                Some(byte) if *byte == quote => {
                                    record.text.push(char::from(quote));
                                    at += 2;
                                }
                                _ => {
                                    at += 1;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            // What is left of the field, which is all of it without quotes.
            loop {
                let rest = &bytes[at..];
                let next = rest.iter().position(|byte| {
                    *byte == self.delimiter
                        || matches!(byte, b'\n' | b'\r')
                        || (self.backslash && *byte == b'\\')
                });
                let Some(next) = next else {
                    if !whole {
                        return Parsed::Incomplete;
                    }
                    record.text.push_str(&text[at..]);
                    self.end(record, from, quoted, escaped);
                    return Parsed::Row(bytes.len());
                };
                record.text.push_str(&text[at..at + next]);
                at += next;
                match bytes[at] {
                    b'\\' if self.backslash => {
                        let Some(c) = text[at + 1..].chars().next() else {
                            if !whole {
                                return Parsed::Incomplete;
                            }
                            record.text.push('\\');
                            at += 1;
                            continue;
                        };
                        if c == 'N' && record.text.len() == from && !quoted {
                            // Left as it is, for comparing it with the text
                            // for NULL.
                            record.text.push_str("\\N");
                        } else {
                            escaped = true;
                            *lines += u64::from(c == '\n');
                            unescape(&mut record.text, c);
                        }
                        at += 1 + c.len_utf8();
                    }
                    b'\n' => {
                        *lines += 1;
                        self.end(record, from, quoted, escaped);
                        return Parsed::Row(at + 1);
                    }
                    b'\r' => {
                        let after = match bytes.get(at + 1) {
                            None if !whole => return Parsed::Incomplete,
                            Some(b'\n') => 2,
                            _ => 1,
                        };
                        *lines += 1;
                        self.end(record, from, quoted, escaped);
                        return Parsed::Row(at + after);
                    }
                    byte => {
                        if let Some(long) = &self.long_delimiter {
                            let rest = &text[at..];
                            if rest.len() < long.len() && !whole {
                                return Parsed::Incomplete;
                            }
                            if !rest.starts_with(long.as_str()) {
                                // The first byte is shared with other
                                // characters, so all of this one is text.
                                let c = rest.chars().next().unwrap_or_default();
                                record.text.push(c);
                                at += c.len_utf8();
                                continue;
                            }
                            at += long.len();
                        } else {
                            debug_assert_eq!(byte, self.delimiter);
                            at += 1;
                        }
                        self.end(record, from, quoted, escaped);
                        break;
                    }
                }
            }
        }
    }

    fn is_null(&self, text: &str) -> bool {
        self.nulls.iter().any(|null| null == text)
    }

    fn end(&self, record: &mut Record, from: usize, quoted: bool, escaped: bool) {
        let kind = match quoted {
            true => CellKind::Quoted,
            false if !escaped && self.is_null(&record.text[from..]) => CellKind::Missing,
            false => CellKind::Plain,
        };
        if kind == CellKind::Missing {
            record.text.truncate(from);
        }
        record.end_cell(kind);
    }
}

/// What MySQL and Postgres write with a backslash.
fn unescape(out: &mut String, c: char) {
    out.push(match c {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        '0' => '\0',
        'b' => '\u{8}',
        c => c,
    });
}

pub(super) fn read(
    path: &Path,
    options: &CsvInput,
    progress: &mut dyn FnMut(u16),
    each: &mut Each,
) -> Result<ReadReport, JobError> {
    let encoding = options.encoding.find()?;
    let input = open_input(path)?;
    let mut meter = Meter::new(&input, progress);
    let source = Text::new(input.reader, encoding);
    read_from(source, path, options, &mut || meter.row(), each)
}

/// Reads what is in memory already.
pub(super) fn read_text(
    text: &str,
    options: &CsvInput,
    each: &mut Each,
) -> Result<ReadReport, JobError> {
    let bytes = std::io::Cursor::new(text.as_bytes().to_vec());
    let source = Text::new(Box::new(bytes), encoding_rs::UTF_8);
    read_from(source, Path::new(""), options, &mut || {}, each)
}

fn read_from(
    mut source: Text,
    path: &Path,
    options: &CsvInput,
    count: &mut dyn FnMut(),
    each: &mut Each,
) -> Result<ReadReport, JobError> {
    let is_bad = |c: char| matches!(c, '\n' | '\r');
    let quote = match options.quote {
        Some(quote) if !quote.is_ascii() || is_bad(quote) => {
            return Err(JobError::invalid("Quotes must be a plain character."));
        }
        quote => quote.map(|quote| quote as u8),
    };
    if is_bad(options.delimiter) || options.quote == Some(options.delimiter) {
        return Err(JobError::invalid(
            "Columns can't be separated by that character.",
        ));
    }
    let mut first = [0; 4];
    let delimiter = options.delimiter.encode_utf8(&mut first);
    let parser = Parser {
        delimiter: delimiter.as_bytes()[0],
        long_delimiter: (delimiter.len() > 1).then(|| delimiter.to_owned()),
        quote,
        backslash: options.backslash,
        nulls: options.nulls.clone(),
    };
    let mut text = String::new();
    let (mut at, mut whole) = (0, false);
    let (mut line, mut skip) = (1, options.skip_lines);
    let mut record = Record::default();
    let mut columns: Option<usize> = None;
    let (mut lines, mut problem) = (0, None);
    loop {
        let rest = &text[at..];
        let parsed = match (rest.is_empty(), whole) {
            (true, true) => break,
            (true, false) => Parsed::Incomplete,
            _ if skip > 0 => match rest.find('\n') {
                Some(end) => {
                    skip -= 1;
                    line += 1;
                    at += end + 1;
                    continue;
                }
                None if whole => break,
                None => Parsed::Incomplete,
            },
            _ => parser.row(rest, whole, &mut record, &mut lines, &mut problem),
        };
        let len = match parsed {
            Parsed::Row(len) => len,
            Parsed::Incomplete => {
                if text.len() - at > MAX_ROW {
                    return Err(JobError::data(format!(
                        "The row that starts on line {line} doesn't end. A quote may be missing."
                    )));
                }
                // Doubling what is there keeps very long values from being
                // read again for each piece.
                let enough = if at == 0 { text.len() * 2 } else { 0 };
                text.drain(..at);
                at = 0;
                loop {
                    whole = !source.more(&mut text, path)?;
                    if whole || text.len() >= enough {
                        break;
                    }
                }
                continue;
            }
        };
        at += len;
        record.line = line;
        line += lines;
        count();
        // A blank line, unless one column makes it a value.
        let is_blank = record.len() == 1 && record.get(0) == ("", CellKind::Missing);
        if is_blank && columns != Some(1) {
            continue;
        }
        let expected = match columns {
            Some(columns) => columns,
            None => {
                let names = match options.header {
                    true => clean_names(record.iter().map(|(text, _)| text.to_owned())),
                    false => numbered(record.len()),
                };
                columns = Some(names.len());
                if each(Item::Columns(&names))?.is_break() {
                    return Ok(ReadReport::default());
                }
                if options.header {
                    continue;
                }
                names.len()
            }
        };
        let reason = match problem {
            Some(problem) => problem.to_owned(),
            None if record.len() != expected => format!(
                "It has {} {} instead of {expected}.",
                record.len(),
                if record.len() == 1 { "value" } else { "values" },
            ),
            None if source.malformed && record.text.contains('\u{fffd}') => {
                format!("It has characters that aren't {}.", source.encoding())
            }
            None => String::new(),
        };
        let item = match reason.is_empty() {
            true => Item::Row(&record),
            false => Item::Bad {
                line: record.line,
                reason: &reason,
            },
        };
        if each(item)? == ControlFlow::Break(()) {
            return Ok(ReadReport::default());
        }
    }
    if columns.is_none() {
        let _ = each(Item::Columns(&[]))?;
    }
    Ok(ReadReport::default())
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            InputFormat, Sample,
            tests::{rows, sample_text},
        },
        *,
    };

    fn read_with(text: &[u8], options: CsvInput) -> Sample {
        sample_text(text, &InputFormat::Csv(options)).unwrap()
    }

    #[test]
    fn quotes_nulls_and_lines() {
        let text = "a,b\r\n1,\"x, \"\"y\"\"\nz\"\r\n\r\n,\"\"\n2,é🦦";
        let sample = read_with(text.as_bytes(), CsvInput::default());
        assert_eq!(sample.columns, ["a", "b"]);
        assert_eq!(
            rows(&sample),
            [
                [Some("1"), Some("x, \"y\"\nz")],
                [None, Some("")],
                [Some("2"), Some("é🦦")]
            ]
        );
        let lines: Vec<_> = sample.rows.iter().map(|row| row.line).collect();
        assert_eq!(lines, [2, 5, 6]);
    }

    #[test]
    fn one_column_can_have_empty_lines() {
        let sample = read_with(b"a\n1\n\n\"\"\n", CsvInput::default());
        assert_eq!(rows(&sample), [[Some("1")], [None], [Some("")]]);
    }

    #[test]
    fn a_file_can_end_within_a_character() {
        let sample = read_with(b"a\n1\n\xc3", CsvInput::default());
        assert_eq!(rows(&sample), [[Some("1")]]);
        assert_eq!(sample.bad.len(), 1);
    }

    #[test]
    fn bad_rows_do_not_stop_the_others() {
        let sample = read_with(b"a,b\n1\n1,2\n1,2,3\n4,\"5\n6,7\n", CsvInput::default());
        assert_eq!(rows(&sample), [[Some("1"), Some("2")]]);
        assert_eq!(
            sample.bad,
            [
                (2, "It has 1 value instead of 2.".into()),
                (4, "It has 3 values instead of 2.".into()),
                (5, "A quote is never closed.".into()),
            ]
        );
    }

    #[test]
    fn other_dialects() {
        let mysql = CsvInput {
            delimiter: '\t',
            quote: None,
            backslash: true,
            header: false,
            nulls: vec!["\\N".into()],
            ..CsvInput::default()
        };
        let sample = read_with(b"a\\tb\t\\N\t\"\t\\\\N\n", mysql);
        assert_eq!(
            sample.columns,
            ["column_1", "column_2", "column_3", "column_4"]
        );
        assert_eq!(
            rows(&sample),
            [[Some("a\tb"), None, Some("\""), Some("\\N")]]
        );
        let wide = CsvInput {
            delimiter: '§',
            skip_lines: 1,
            ..CsvInput::default()
        };
        let sample = read_with("comment\na§b\n£§2\n".as_bytes(), wide);
        assert_eq!(rows(&sample), [[Some("£"), Some("2")]]);
    }

    #[test]
    fn encodings() {
        let input = |encoding: &str| CsvInput {
            encoding: Encoding(encoding.into()),
            ..CsvInput::default()
        };
        let text = "a;b\nGrüße,€\n";
        let latin = encoding_rs::WINDOWS_1252.encode(text).0;
        let sample = read_with(&latin, input("windows-1252"));
        assert_eq!(sample.bad.len(), 1);
        let utf16: Vec<_> = [0xfeff_u16]
            .into_iter()
            .chain("a,b\nGrüße,🦦\n".encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let sample = read_with(&utf16, input("UTF-16LE"));
        assert_eq!(sample.columns, ["a", "b"]);
        assert_eq!(rows(&sample), [[Some("Grüße"), Some("🦦")]]);
        let sample = read_with(&latin, input("UTF-8"));
        assert_eq!(sample.bad.len(), 1);
        let sample = read_with(b"a\n\xff\nb\n", input("UTF-8"));
        assert_eq!(
            sample.bad,
            [(2, "It has characters that aren't UTF-8.".into())]
        );
        let sample = read_with("\u{feff}a\n1\n".as_bytes(), input("UTF-8"));
        assert_eq!(sample.columns, ["a"]);
    }

    /// Pieces end anywhere, so every way to cut must give the same rows.
    #[test]
    fn pieces_of_any_size() {
        struct Slow(Vec<u8>, usize);
        impl Read for Slow {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let len = self.1.min(self.0.len()).min(out.len());
                out[..len].copy_from_slice(&self.0[..len]);
                self.0.drain(..len);
                Ok(len)
            }
        }
        let text = "a,\"b\"\"\r\nc\"\r\né,\"🦦\"\n\"\",\n";
        let parser = Parser {
            delimiter: b',',
            long_delimiter: None,
            quote: Some(b'"'),
            backslash: false,
            nulls: vec![String::new()],
        };
        for size in 1..text.len() {
            let slow = Slow(text.as_bytes().to_vec(), size);
            let mut source = Text::new(Box::new(slow), encoding_rs::UTF_8);
            let (mut text, mut whole, mut found) = (String::new(), false, Vec::new());
            let (mut record, mut lines, mut problem) = (Record::default(), 0, None);
            while !(whole && text.is_empty()) {
                match parser.row(&text, whole, &mut record, &mut lines, &mut problem) {
                    Parsed::Row(len) if !text.is_empty() => {
                        text.drain(..len);
                        found.push(record.clone());
                    }
                    _ => whole = !source.more(&mut text, Path::new("a")).unwrap(),
                }
            }
            let cells: Vec<Vec<_>> = found.iter().map(|record| record.iter().collect()).collect();
            assert_eq!(
                cells,
                [
                    [("a", CellKind::Plain), ("b\"\r\nc", CellKind::Quoted)],
                    [("é", CellKind::Plain), ("🦦", CellKind::Quoted)],
                    [("", CellKind::Quoted), ("", CellKind::Missing)],
                ],
                "in pieces of {size}"
            );
        }
    }
}
