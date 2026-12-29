//! Guesses how a file is written, from its start.

use std::{
    io::{Cursor, Read},
    path::Path,
};

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};

use super::{
    CellKind, CsvInput, Encoding, ExcelInput, InputFormat, JsonInput, Record, Sample, XmlInput,
    json, xml,
};
use crate::transfer::{JobError, file::Input, open_input};

/// How much of a file is looked at.
const LOOKED_AT: usize = 256 * 1024;

/// If two fit equally well, the one that is rarer in text comes first.
const DELIMITERS: [char; 5] = ['\t', '|', ';', ',', ':'];

/// Proposes how to read a file, by its content first and its name second.
pub fn detect(path: &Path) -> Result<InputFormat, JobError> {
    let mut input = open_input(path)?;
    let start = head(&mut input, path)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_ascii_lowercase();
    let name = name.trim_end_matches(".gz").trim_end_matches(".zst");
    let is = |extensions: &[&str]| extensions.iter().any(|extension| name.ends_with(extension));
    // Old Excel files start like other Office files.
    if start.starts_with(b"PK") || start.starts_with(&[0xd0, 0xcf, 0x11, 0xe0]) {
        return Ok(InputFormat::Excel(ExcelInput::default()));
    }
    let encoding = encoding(&start);
    let (text, ..) = encoding.decode(&start);
    let text = match start.len() < LOOKED_AT {
        true => &*text,
        // The last line is cut, and maybe the last character.
        false => text.rsplit_once('\n').map_or(&*text, |(text, _)| text),
    };
    let first = text.trim_start().chars().next();
    let is_csv = is(&[".csv", ".tsv", ".txt", ".tab"]);
    if !is_csv && first == Some('<') {
        let row = xml::row_elements(path)?.into_iter().next();
        let row = row.map(|(name, _)| name).unwrap_or_default();
        return Ok(InputFormat::Xml(XmlInput { row }));
    }
    if is(&[".json", ".jsonl", ".ndjson"]) || (!is_csv && matches!(first, Some('{' | '['))) {
        let rows = match first {
            Some('{') => json::find_rows(text),
            _ => Vec::new(),
        };
        let format = InputFormat::Json(JsonInput {
            path: rows,
            flatten: true,
        });
        // What can't be read is told when reading it.
        let is_mixed = super::sample(path, &format, 1000).is_ok_and(|sample| has_mixed(&sample));
        return Ok(match format {
            InputFormat::Json(json) if is_mixed => InputFormat::Json(JsonInput {
                flatten: false,
                ..json
            }),
            format => format,
        });
    }
    Ok(InputFormat::Csv(csv(text, encoding.name())))
}

/// Whether a field is an object in one row and something else in another. Its
/// values would be spread over several columns.
fn has_mixed(sample: &Sample) -> bool {
    sample.columns.iter().enumerate().any(|(ix, name)| {
        let inner = format!("{name}.");
        let has_value = |(text, kind)| kind != CellKind::Missing && text != "{}";
        sample.columns.iter().any(|other| other.starts_with(&inner))
            && sample.rows.iter().any(|row| has_value(row.get(ix)))
    })
}

fn head(input: &mut Input, path: &Path) -> Result<Vec<u8>, JobError> {
    let mut start = Vec::new();
    let read = (&mut input.reader)
        .take(LOOKED_AT as u64)
        .read_to_end(&mut start);
    read.map_err(|error| JobError::file(path, "read", &error))?;
    Ok(start)
}

/// Opens a file that says itself how it is encoded, as XML does. `None` if it
/// doesn't.
pub(super) fn open_text(path: &Path) -> Result<(Input, Option<Encoding>), JobError> {
    let mut input = open_input(path)?;
    let mut start = vec![0; 1024];
    let mut len = 0;
    while len < start.len() {
        let read = input.reader.read(&mut start[len..]);
        match read.map_err(|error| JobError::file(path, "read", &error))? {
            0 => break,
            read => len += read,
        }
    }
    start.truncate(len);
    let encoding = match encoding_rs::Encoding::for_bom(&start) {
        Some((encoding, _)) => Some(encoding.name().to_owned()),
        None => declared(&start).or_else(|| utf16(&start).map(|e| e.name().to_owned())),
    };
    let rest = std::mem::replace(&mut input.reader, Box::new(std::io::empty()));
    input.reader = Box::new(Cursor::new(start).chain(rest));
    Ok((input, encoding.map(Encoding)))
}

/// What `<?xml version="1.0" encoding="…"?>` says.
fn declared(start: &[u8]) -> Option<String> {
    let start = String::from_utf8_lossy(start);
    let (declaration, _) = start.trim_start().strip_prefix("<?xml")?.split_once("?>")?;
    let (_, value) = declaration.split_once("encoding")?;
    let value = value.trim_start().strip_prefix('=')?.trim_start();
    let quote = value.chars().next()?;
    let (name, _) = value[quote.len_utf8()..].split_once(quote)?;
    Some(name.to_owned())
}

/// UTF-16 without a mark: every other byte of western text is 0.
fn utf16(start: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let zeros = |odd: usize| {
        let bytes = start.iter().skip(odd).step_by(2);
        bytes.filter(|byte| **byte == 0).count()
    };
    let half = start.len() / 2;
    match (zeros(0), zeros(1)) {
        (even, odd) if odd * 10 > half * 4 && even * 20 < half => Some(encoding_rs::UTF_16LE),
        (even, odd) if even * 10 > half * 4 && odd * 20 < half => Some(encoding_rs::UTF_16BE),
        _ => None,
    }
}

fn encoding(start: &[u8]) -> &'static encoding_rs::Encoding {
    if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(start) {
        return encoding;
    }
    if let Some(encoding) = utf16(start) {
        return encoding;
    }
    let is_utf8 = match std::str::from_utf8(start) {
        Ok(_) => true,
        // Only the last character is cut.
        Err(error) => error.error_len().is_none() && start.len() == LOOKED_AT,
    };
    if is_utf8 {
        return encoding_rs::UTF_8;
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(start, start.len() < LOOKED_AT);
    detector.guess(None, Utf8Detection::Deny)
}

fn csv(text: &str, encoding: &str) -> CsvInput {
    // Excel writes this line for itself.
    let named = text
        .strip_prefix("sep=")
        .and_then(|rest| rest.chars().next());
    let base = CsvInput {
        encoding: Encoding(encoding.to_owned()),
        skip_lines: u64::from(named.is_some()),
        ..CsvInput::default()
    };
    let mut best: Option<(f64, CsvInput)> = None;
    for delimiter in named.map_or(DELIMITERS.to_vec(), |named| vec![named]) {
        for quote in ['"', '\''] {
            let starts_quoted = text.starts_with(quote)
                || text.contains(&format!("{delimiter}{quote}"))
                || text.contains(&format!("\n{quote}"));
            if quote == '\'' && !starts_quoted {
                continue;
            }
            let options = CsvInput {
                delimiter,
                quote: Some(quote),
                ..base.clone()
            };
            let Ok(sample) = parse(text, &options) else {
                continue;
            };
            let score = score(&sample);
            if best.as_ref().is_none_or(|(other, _)| score > *other) {
                best = Some((score, options));
            }
        }
    }
    let mut options = match best {
        Some((score, options)) if score > 0.0 => options,
        // A single column has nothing to separate it.
        _ => base,
    };
    options.backslash = text.contains('\\') && has_backslashes(text, &options);
    if let Ok(sample) = parse(text, &options) {
        options.header = has_header(&sample);
        let bare = |wanted: &str| {
            let mut cells = sample.rows.iter().flat_map(|row| row.iter());
            cells.any(|(text, kind)| kind == CellKind::Plain && text == wanted)
        };
        for null in ["\\N", "NULL", "null"] {
            if bare(null) {
                options.nulls.push(null.to_owned());
            }
        }
    }
    options
}

/// Whether a backslash escapes the character after it. A wrong yes changes
/// values, so it takes proof: rows that fit only that way, or the `\N` of a
/// file without quotes, as databases write it.
fn has_backslashes(text: &str, options: &CsvInput) -> bool {
    let with = CsvInput {
        backslash: true,
        ..options.clone()
    };
    let (Ok(without), Ok(with)) = (parse(text, options), parse(text, &with)) else {
        return false;
    };
    let cells: Vec<_> = without.rows.iter().flat_map(Record::iter).collect();
    let has_quotes = cells.iter().any(|(_, kind)| *kind == CellKind::Quoted);
    let has_null = cells.contains(&("\\N", CellKind::Plain));
    with.bad.len() < without.bad.len() || (has_null && !has_quotes && options.delimiter == '\t')
}

/// Reads the text as if it had no header.
fn parse(text: &str, options: &CsvInput) -> Result<Sample, JobError> {
    let options = CsvInput {
        header: false,
        encoding: Encoding::default(),
        ..options.clone()
    };
    let mut sample = Sample::default();
    super::csv::read_text(text, &options, &mut |item| {
        match item {
            super::Item::Columns(columns) => sample.columns = columns.to_vec(),
            super::Item::Row(row) => sample.rows.push(row.clone()),
            super::Item::Bad { line, reason } => sample.bad.push((line, reason.to_owned())),
        }
        Ok(match sample.rows.len() + sample.bad.len() < 1000 {
            true => std::ops::ControlFlow::Continue(()),
            false => std::ops::ControlFlow::Break(()),
        })
    })?;
    Ok(sample)
}

/// High if every row has the same number of columns, and there are some.
fn score(sample: &Sample) -> f64 {
    let columns = sample.columns.len();
    if columns < 2 {
        return 0.0;
    }
    let (good, bad) = (sample.rows.len() as f64, sample.bad.len() as f64);
    let share = good / (good + bad);
    share * share * (1.0 + (columns as f64).ln())
}

/// Names are short text, all different, and unlike what is below them.
fn has_header(sample: &Sample) -> bool {
    let Some(first) = sample.rows.first() else {
        return true;
    };
    let names: Vec<_> = first.iter().collect();
    let looks_like_value = |text: &str| {
        let text = text.trim();
        let digits = text.bytes().filter(u8::is_ascii_digit).count();
        text.is_empty() || digits * 2 > text.len() || matches!(text, "true" | "false")
    };
    let has_values = names.iter().any(|(text, _)| looks_like_value(text));
    let mut texts: Vec<_> = names.iter().map(|(text, _)| *text).collect();
    texts.sort_unstable();
    texts.dedup();
    let is_unique = texts.len() == names.len();
    let is_short = names
        .iter()
        .all(|(text, _)| text.chars().count() <= 63 && !text.contains('\n'));
    !has_values && is_unique && is_short
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detected(name: &str, bytes: &[u8]) -> InputFormat {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        detect(&path).unwrap()
    }

    fn detected_csv(text: &str) -> CsvInput {
        match detected("a.csv", text.as_bytes()) {
            InputFormat::Csv(options) => options,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn separators_and_headers() {
        let german =
            detected_csv("Name;Preis;Datum\nOtter;1.234,50;24.12.2025\nBiber;2,00;1.1.2026\n");
        assert_eq!((german.delimiter, german.header), (';', true));
        let tabs = detected_csv("1\ta, b\n2\tc, d\n");
        assert_eq!((tabs.delimiter, tabs.header), ('\t', false));
        let quoted = detected_csv("a,b\n\"x;y;z\",\"1;2\"\n\"p;q;r\",\"3;4\"\n");
        assert_eq!(quoted.delimiter, ',');
        let one = detected_csv("name\nOtter\nBiber\n");
        assert_eq!((one.delimiter, one.header), (',', true));
        let excel = detected_csv("sep=|\na|b\n1|2\n");
        assert_eq!(
            (excel.delimiter, excel.skip_lines, excel.header),
            ('|', 1, true)
        );
        let single = detected_csv("a,b\n'x, y',1\n'z, ''q''',2\n");
        assert_eq!(single.quote, Some('\''));
        assert!(detected_csv("").header);
    }

    #[test]
    fn nulls_of_mysql() {
        let mysql = detected_csv("1\t\\N\ta\\tb\n2\tx\ty\n");
        assert!(mysql.backslash && mysql.nulls.contains(&"\\N".to_owned()));
        assert!(
            detected_csv("a,b\n1,NULL\n")
                .nulls
                .contains(&"NULL".to_owned())
        );
        assert_eq!(detected_csv("a,b\n1,\"NULL\"\n").nulls, [""]);
    }

    #[test]
    fn encodings() {
        let text = "Name,Straße\nJürgen,Königsallee\nZoë,Façade à côté\n";
        let encoding = |bytes: &[u8]| match detected("a.csv", bytes) {
            InputFormat::Csv(options) => options.encoding.0,
            other => panic!("{other:?}"),
        };
        assert_eq!(encoding(text.as_bytes()), "UTF-8");
        assert_eq!(
            encoding(&encoding_rs::WINDOWS_1252.encode(text).0),
            "windows-1252"
        );
        let utf16: Vec<_> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(encoding(&utf16), "UTF-16LE");
    }

    #[test]
    fn a_declaration_with_odd_quotes_is_read() {
        let name = |start: &[u8]| declared(start);
        assert_eq!(name(b"<?xml encoding='UTF-8'?>").as_deref(), Some("UTF-8"));
        // The quote takes more than one byte, or isn't text at all.
        let odd = "<?xml encoding=“UTF-8“?>";
        assert_eq!(name(odd.as_bytes()).as_deref(), Some("UTF-8"));
        assert_eq!(name(b"<?xml encoding=\xe8UTF-8\"?>"), None);
        assert_eq!(name(b"<?xml encoding=?>"), None);
    }

    #[test]
    fn other_formats_by_content() {
        assert!(matches!(
            detected("a", b"[{\"a\":1}]"),
            InputFormat::Json(_)
        ));
        assert!(matches!(
            detected("a.jsonl", b"1\n2\n"),
            InputFormat::Json(_)
        ));
        assert!(matches!(
            detected("a", b" <a><b/><b/></a>"),
            InputFormat::Xml(_)
        ));
        let nested = detected("a.json", b"{\"n\": 1, \"rows\": [{\"a\": 1}]}");
        let InputFormat::Json(nested) = nested else {
            panic!()
        };
        assert_eq!(nested.path, ["rows"]);
        let flattens = |text: &[u8]| match detected("a.jsonl", text) {
            InputFormat::Json(json) => json.flatten,
            other => panic!("{other:?}"),
        };
        assert!(flattens(
            b"{\"a\": {\"b\": 1}}\n{\"a\": null}\n{\"a\": {}}\n"
        ));
        assert!(!flattens(b"{\"a\": {\"b\": 1}}\n{\"a\": [1]}\n"));
        let latin = b"<?xml version='1.0' encoding='iso-8859-1'?><a><b>\xe9</b><b>x</b></a>";
        let InputFormat::Xml(options) = detected("a.xml", latin) else {
            panic!()
        };
        assert_eq!(options.row, "a/b");
        let format = InputFormat::Xml(options);
        let sample = super::super::tests::sample_text(latin, &format).unwrap();
        assert_eq!(sample.rows[0].get(0).0, "é");
    }
}
