use std::{io::BufReader, ops::ControlFlow, path::Path};

use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use serde::{Deserialize, Serialize};

use super::{
    CellKind, Each, Meter, Named, ReadReport,
    csv::{Text, Utf8},
    detect,
};
use crate::transfer::JobError;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct XmlInput {
    /// The element that is a row, with those around it, such as
    /// `shop/orders/order`.
    pub row: String,
}

/// More would only be a broken file.
const MAX_DEPTH: usize = 200;

pub(super) fn read(
    path: &Path,
    options: &XmlInput,
    progress: &mut dyn FnMut(u16),
    each: &mut Each,
) -> Result<ReadReport, JobError> {
    let (input, encoding) = detect::open_text(path)?;
    let mut meter = Meter::new(&input, progress);
    let text = Text::new(input.reader, encoding.unwrap_or_default().find()?);
    let mut rows = Named::new(each);
    let mut stopped = false;
    walk(
        BufReader::new(Utf8::new(text, path)),
        &options.row,
        &mut |row| {
            meter.row();
            let flow = rows.row(row.line, row.values())?;
            stopped = flow.is_break();
            Ok(flow)
        },
        &mut |_| ControlFlow::Continue(()),
    )?;
    if !stopped {
        let _ = rows.release()?;
    }
    Ok(rows.fields.report())
}

/// One row while it is read.
struct Row {
    line: u64,
    /// The names of the open elements inside the row.
    open: Vec<Open>,
    values: Vec<(String, Option<String>)>,
}

struct Open {
    name: String,
    text: String,
    is_nil: bool,
    /// It has attributes or elements, so space around them is no text.
    has_parts: bool,
}

impl Row {
    fn name(&self) -> String {
        let names: Vec<_> = self
            .open
            .iter()
            .skip(1)
            .map(|open| open.name.as_str())
            .collect();
        names.join(".")
    }

    /// What appears more than once in a row becomes a JSON array.
    fn values(self) -> Vec<(String, String, CellKind)> {
        let mut all: Vec<(String, Vec<Option<String>>)> = Vec::new();
        for (name, value) in self.values {
            match all.iter_mut().find(|(other, _)| *other == name) {
                Some((_, values)) => values.push(value),
                None => all.push((name, vec![value])),
            }
        }
        let one = |(name, mut values): (String, Vec<Option<String>>)| {
            if values.len() > 1 {
                let list = serde_json::to_string(&values).unwrap_or_default();
                return (name, list, CellKind::Exact);
            }
            match values.pop().flatten() {
                Some(text) => (name, text, CellKind::Quoted),
                None => (name, String::new(), CellKind::Missing),
            }
        };
        all.into_iter().map(one).collect()
    }

    fn attributes(&mut self, tag: &BytesStart, prefix: &str) -> Result<(), String> {
        for attribute in tag.attributes() {
            let attribute = attribute.map_err(|error| format!("{error}"))?;
            let name = attribute.key.as_ref().to_owned();
            if name.starts_with("xmlns") {
                continue;
            }
            let value = quick_xml::escape::unescape(&attribute.value)
                .map_err(|error| format!("{error}"))?;
            if name.ends_with(":nil") {
                if let Some(open) = self.open.last_mut() {
                    open.is_nil = matches!(&*value, "true" | "1");
                }
                continue;
            }
            let name = match prefix.is_empty() {
                true => format!("@{name}"),
                false => format!("{prefix}.@{name}"),
            };
            self.values.push((name, Some(value.into_owned())));
            if let Some(open) = self.open.last_mut() {
                open.has_parts = true;
            }
        }
        Ok(())
    }

    fn close(&mut self) {
        let name = self.name();
        let Some(open) = self.open.pop() else { return };
        let is_row = self.open.is_empty();
        let is_space = open.text.trim().is_empty();
        if (open.has_parts || is_row) && is_space {
            return;
        }
        let name = match (is_row, open.has_parts) {
            (true, _) => "text".to_owned(),
            (false, true) => format!("{name}.text"),
            (false, false) => name,
        };
        let text = match open.has_parts || is_row {
            true => open.text.trim().to_owned(),
            false => open.text,
        };
        self.values.push((name, (!open.is_nil).then_some(text)));
    }
}

/// Goes through a file, hands over each row, and shows every open element to
/// `seen`.
fn walk(
    reader: impl std::io::BufRead,
    row_path: &str,
    each: &mut dyn FnMut(Row) -> Result<ControlFlow<()>, JobError>,
    seen: &mut dyn FnMut(&[String]) -> ControlFlow<()>,
) -> Result<(), JobError> {
    let mut reader = Reader::from_reader(reader);
    let mut buffer = Vec::new();
    let mut path: Vec<String> = Vec::new();
    let mut row: Option<Row> = None;
    let mut line = 1_u64;
    let broken = |line: u64, reason: &dyn std::fmt::Display| {
        JobError::data(format!("This isn't valid XML. Line {line}: {reason}."))
    };
    loop {
        buffer.clear();
        let event = reader
            .read_event_into(&mut buffer)
            .map_err(|error| broken(line, &error))?;
        let start_line = line;
        line += event.bytes().filter(|byte| *byte == b'\n').count() as u64;
        let is_empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                let name = tag.name().as_ref().to_owned();
                path.push(name.clone());
                if path.len() > MAX_DEPTH {
                    return Err(broken(line, &"elements are nested too deeply"));
                }
                if seen(&path).is_break() {
                    return Ok(());
                }
                if row.is_none() && matches(&path, row_path) {
                    row = Some(Row {
                        line: start_line,
                        open: Vec::new(),
                        values: Vec::new(),
                    });
                }
                if let Some(row) = &mut row {
                    if let Some(parent) = row.open.last_mut() {
                        parent.has_parts = true;
                    }
                    row.open.push(Open {
                        name,
                        text: String::new(),
                        is_nil: false,
                        has_parts: false,
                    });
                    let prefix = row.name();
                    row.attributes(&tag, &prefix)
                        .map_err(|error| broken(line, &error))?;
                }
                if !is_empty {
                    continue;
                }
                path.pop();
            }
            Event::End(_) => {
                path.pop();
            }
            Event::Text(text) => {
                if let Some(open) = row.as_mut().and_then(|row| row.open.last_mut()) {
                    open.text.push_str(&text);
                }
                continue;
            }
            Event::CData(text) => {
                if let Some(open) = row.as_mut().and_then(|row| row.open.last_mut()) {
                    open.text.push_str(&text);
                }
                continue;
            }
            Event::GeneralRef(name) => {
                let text = quick_xml::escape::unescape(&format!("&{};", &*name))
                    .map_err(|error| broken(line, &error))?
                    .into_owned();
                if let Some(open) = row.as_mut().and_then(|row| row.open.last_mut()) {
                    open.text.push_str(&text);
                }
                continue;
            }
            Event::Eof if path.is_empty() => return Ok(()),
            Event::Eof => return Err(broken(line, &"the file ends too early")),
            _ => continue,
        }
        // An element has ended.
        if let Some(open) = &mut row {
            open.close();
            if open.open.is_empty()
                && let Some(row) = row.take()
                && each(row)?.is_break()
            {
                return Ok(());
            }
        }
    }
}

/// `path` as a whole, or only its last names.
fn matches(open: &[String], path: &str) -> bool {
    let wanted: Vec<_> = path.split('/').filter(|name| !name.is_empty()).collect();
    !wanted.is_empty()
        && open.len() >= wanted.len()
        && open[open.len() - wanted.len()..].iter().eq(wanted.iter())
}

/// Elements that could be rows, the likeliest first, and how many of them are
/// at the start of the file.
pub fn row_elements(path: &Path) -> Result<Vec<(String, usize)>, JobError> {
    let (input, encoding) = detect::open_text(path)?;
    let text = Text::new(input.reader, encoding.unwrap_or_default().find()?);
    let mut found: Vec<(String, usize, bool)> = Vec::new();
    let mut count = 0;
    let walked = walk(
        BufReader::new(Utf8::new(text, path)),
        "",
        &mut |_| Ok(ControlFlow::Continue(())),
        &mut |open| {
            let name = open.join("/");
            if let Some((parent, _)) = name.rsplit_once('/')
                && let Some((.., has_elements)) =
                    found.iter_mut().find(|(other, ..)| other == parent)
            {
                *has_elements = true;
            }
            match found.iter_mut().find(|(other, ..)| *other == name) {
                Some((_, count, _)) => *count += 1,
                None => found.push((name, 1, false)),
            }
            count += 1;
            match count < 20_000 && found.len() < 500 {
                true => ControlFlow::Continue(()),
                false => ControlFlow::Break(()),
            }
        },
    );
    // What was found before an error is still a good guess.
    if found.is_empty() {
        walked?;
    }
    // Rows repeat, have parts, and aren't inside of other rows.
    found.sort_by_key(|(name, count, has_elements)| {
        let depth = name.matches('/').count();
        (*count < 2, !has_elements, depth, std::cmp::Reverse(*count))
    });
    Ok(found
        .into_iter()
        .map(|(name, count, _)| (name, count))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            InputFormat,
            tests::{rows, sample_text},
        },
        *,
    };

    const TEXT: &str = r#"<?xml version="1.0"?>
<shop xmlns:xsi="x"><!-- a
b --><orders>
  <order id="1&amp;"><who><name>É &lt;b&gt; &#x1F9A6;</name></who><tag>a</tag><tag>b</tag><n/></order>
  <order id="2"><who age="3"> x </who><note><![CDATA[<raw>]]> </note><n xsi:nil="true"/></order>
</orders></shop>"#;

    #[test]
    fn rows_with_nested_and_repeated_elements() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), TEXT).unwrap();
        assert_eq!(
            row_elements(file.path()).unwrap()[0],
            ("shop/orders/order".into(), 2)
        );

        let format = InputFormat::Xml(XmlInput {
            row: "shop/orders/order".into(),
        });
        let sample = sample_text(TEXT.as_bytes(), &format).unwrap();
        assert_eq!(
            sample.columns,
            [
                "@id", "who.name", "tag", "n", "who.@age", "who.text", "note"
            ]
        );
        assert_eq!(
            rows(&sample),
            [
                [
                    Some("1&"),
                    Some("É <b> 🦦"),
                    Some("[\"a\",\"b\"]"),
                    Some(""),
                    None,
                    None,
                    None
                ],
                [
                    Some("2"),
                    None,
                    None,
                    None,
                    Some("3"),
                    Some("x"),
                    Some("<raw> ")
                ],
            ]
        );
        assert_eq!(sample.rows[1].line, 5);
    }

    #[test]
    fn broken_files() {
        let format = InputFormat::Xml(XmlInput { row: "a".into() });
        for text in ["<x><a>1</a>", "<x>\n<a>1</b></x>", "<a>&nope;</a>"] {
            assert!(sample_text(text.as_bytes(), &format).is_err(), "{text}");
        }
    }
}
