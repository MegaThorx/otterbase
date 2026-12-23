use std::{fmt, ops::ControlFlow, path::Path};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor},
};
use serde_json::value::RawValue;

use super::{CellKind, Each, Meter, Named, ReadReport, csv::Text};
use crate::{data::json::compact, transfer::JobError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JsonInput {
    /// The names that lead to the array with the rows. Empty if the file is
    /// that array, or has a row on each line.
    pub path: Vec<String>,
    /// Objects within a row become columns of their own, such as
    /// `address.city`. Otherwise they stay JSON.
    pub flatten: bool,
}

impl Default for JsonInput {
    fn default() -> Self {
        Self {
            path: Vec::new(),
            flatten: true,
        }
    }
}

/// Cuts a file into values without reading more than one at a time.
pub(super) struct Scanner<'p> {
    source: Text,
    path: &'p Path,
    text: String,
    at: usize,
    whole: bool,
    pub line: u64,
}

impl<'p> Scanner<'p> {
    pub fn new(source: Text, path: &'p Path) -> Self {
        Self {
            source,
            path,
            text: String::new(),
            at: 0,
            whole: false,
            line: 1,
        }
    }

    fn more(&mut self) -> Result<bool, JobError> {
        if self.whole {
            return Ok(false);
        }
        self.whole = !self.source.more(&mut self.text, self.path)?;
        Ok(!self.whole)
    }

    /// The next byte that isn't space, without taking it.
    pub fn peek(&mut self) -> Result<Option<u8>, JobError> {
        loop {
            let bytes = &self.text.as_bytes()[self.at..];
            let next = bytes.iter().position(|b| !b" \n\r\t".contains(b));
            let space = &bytes[..next.unwrap_or(bytes.len())];
            self.line += space.iter().filter(|b| **b == b'\n').count() as u64;
            self.at += space.len();
            if next.is_some() {
                return Ok(Some(self.text.as_bytes()[self.at]));
            }
            self.text.clear();
            self.at = 0;
            if !self.more()? {
                return Ok(None);
            }
        }
    }

    pub fn take(&mut self, byte: u8) -> Result<bool, JobError> {
        let found = self.peek()? == Some(byte);
        self.at += usize::from(found);
        Ok(found)
    }

    /// Takes the next value, or what stands in its place.
    pub fn value(&mut self) -> Result<&str, JobError> {
        self.peek()?;
        let (mut depth, mut in_text, mut seen) = (0_usize, false, 0);
        loop {
            let bytes = &self.text.as_bytes()[self.at..];
            let mut end = None;
            while seen < bytes.len() {
                let byte = bytes[seen];
                if in_text {
                    match byte {
                        b'\\' => seen += 1,
                        b'"' => {
                            in_text = false;
                            if depth == 0 {
                                end = Some(seen + 1);
                                break;
                            }
                        }
                        _ => {}
                    }
                } else {
                    match byte {
                        b'"' if depth == 0 && seen > 0 => {
                            end = Some(seen);
                            break;
                        }
                        b'"' => in_text = true,
                        b'{' | b'[' if depth == 0 && seen > 0 => {
                            end = Some(seen);
                            break;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' if depth <= 1 => {
                            // Closes this value, or one around it.
                            end = Some(seen + depth);
                            break;
                        }
                        b'}' | b']' => depth -= 1,
                        b',' | b':' | b' ' | b'\n' | b'\r' | b'\t' if depth == 0 => {
                            end = Some(seen);
                            break;
                        }
                        _ => {}
                    }
                }
                seen += 1;
            }
            if let Some(end) = end {
                return Ok(self.pass(end));
            }
            if self.at > 0 {
                self.text.drain(..self.at);
                self.at = 0;
            }
            if !self.more()? {
                return Ok(self.pass(self.text.len()));
            }
        }
    }

    fn pass(&mut self, len: usize) -> &str {
        let value = &self.text[self.at..self.at + len];
        self.line += value.bytes().filter(|b| *b == b'\n').count() as u64;
        self.at += len;
        value
    }

    /// Takes the rest of the line.
    fn skip_line(&mut self) -> Result<(), JobError> {
        loop {
            if let Some(end) = self.text[self.at..].find('\n') {
                self.at += end;
                return Ok(());
            }
            self.at = self.text.len();
            if !self.more()? {
                return Ok(());
            }
        }
    }

    pub fn broken(&self, reason: impl fmt::Display) -> JobError {
        JobError::data(format!(
            "This isn't valid JSON. Line {}: {reason}",
            self.line
        ))
    }

    /// Goes to the array at the end of `path`. The name was found if this is
    /// `true`.
    fn enter(&mut self, path: &[String]) -> Result<bool, JobError> {
        for wanted in path {
            if !self.take(b'{')? {
                return Ok(false);
            }
            loop {
                if self.take(b'}')? {
                    return Ok(false);
                }
                let name = self.value()?.to_owned();
                let name: String =
                    serde_json::from_str(&name).map_err(|_| self.broken("a name is missing."))?;
                if !self.take(b':')? {
                    return Err(self.broken("a colon is missing."));
                }
                if name == *wanted {
                    break;
                }
                self.value()?;
                if !self.take(b',')? && self.peek()? != Some(b'}') {
                    return Err(self.broken("a comma is missing."));
                }
            }
        }
        Ok(true)
    }
}

/// The members of an object in their order, with values as they are written.
struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Members<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = Members<'de>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Reader)
    }
}

/// Deeper objects stay JSON.
const MAX_DEPTH: usize = 8;

type Values = Vec<(String, String, CellKind)>;

/// The columns of one row, or what is wrong with it.
pub(super) fn members(text: &str, flatten: bool) -> Result<Values, serde_json::Error> {
    let mut values = Vec::new();
    match text.as_bytes().first() {
        Some(b'{') => object(text, "", if flatten { MAX_DEPTH } else { 0 }, &mut values)?,
        Some(b'[') => {
            let items: Vec<&RawValue> = serde_json::from_str(text)?;
            for (ix, item) in items.into_iter().enumerate() {
                values.push(scalar(format!("column_{}", ix + 1), item.get())?);
            }
        }
        _ => values.push(scalar("value".into(), text)?),
    }
    Ok(values)
}

fn object(
    text: &str,
    prefix: &str,
    depth: usize,
    values: &mut Values,
) -> Result<(), serde_json::Error> {
    for (name, value) in serde_json::from_str::<Members>(text)?.0 {
        let name = format!("{prefix}{name}");
        let value = value.get();
        // An empty object has no columns, so it would get lost.
        let is_nested = value.starts_with('{') && !value[1..].trim_start().starts_with('}');
        if is_nested && depth > 0 {
            object(value, &format!("{name}."), depth - 1, values)?;
        } else {
            values.push(scalar(name, value)?);
        }
    }
    Ok(())
}

fn scalar(name: String, value: &str) -> Result<(String, String, CellKind), serde_json::Error> {
    let (text, kind) = match value.as_bytes().first() {
        Some(b'"') => (serde_json::from_str(value)?, CellKind::Quoted),
        Some(b'{' | b'[') => (compact(value), CellKind::Exact),
        _ if value == "null" => (String::new(), CellKind::Missing),
        _ => {
            serde_json::from_str::<&RawValue>(value)?;
            (value.to_owned(), CellKind::Exact)
        }
    };
    Ok((name, text, kind))
}

pub(super) fn describe(error: &serde_json::Error) -> String {
    let message = error.to_string();
    let message = message.split(" at line ").next().unwrap_or(&message);
    let mut message = message.to_owned();
    if let Some(first) = message.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    format!("{message}.")
}

pub(super) fn read(
    path: &Path,
    options: &JsonInput,
    progress: &mut dyn FnMut(u16),
    each: &mut Each,
) -> Result<ReadReport, JobError> {
    let (input, encoding) = super::detect::open_text(path)?;
    let mut meter = Meter::new(&input, progress);
    let encoding = encoding.unwrap_or_default();
    let mut scanner = Scanner::new(Text::new(input.reader, encoding.find()?), path);
    if !scanner.enter(&options.path)? {
        return Err(JobError::invalid(format!(
            "The file has no “{}”.",
            options.path.join(".")
        )));
    }
    let in_array = scanner.take(b'[')?;
    if !in_array && !options.path.is_empty() {
        return Err(JobError::invalid(format!(
            "“{}” isn't an array.",
            options.path.join(".")
        )));
    }
    let mut rows = Named::new(each);
    let mut stopped = false;
    loop {
        match scanner.peek()? {
            None if in_array => {
                let _ = rows.release()?;
                return Err(scanner.broken("the file ends too early."));
            }
            None => break,
            Some(b']') if in_array => break,
            Some(_) => {}
        }
        let line = scanner.line;
        let values = match members(scanner.value()?, options.flatten) {
            Ok(values) => values,
            // The next line has a new value.
            Err(error) if !in_array => {
                let reason = describe(&error);
                scanner.skip_line()?;
                if rows.release()?.is_break()
                    || (rows.each)(super::Item::Bad {
                        line,
                        reason: &reason,
                    })?
                    .is_break()
                {
                    stopped = true;
                    break;
                }
                continue;
            }
            Err(error) => {
                let _ = rows.release()?;
                let reason = describe(&error);
                return Err(JobError::data(format!(
                    "This isn't valid JSON. Line {line}: {reason}"
                )));
            }
        };
        meter.row();
        if rows.row(line, values)? == ControlFlow::Break(()) {
            stopped = true;
            break;
        }
        if in_array && !scanner.take(b',')? && scanner.peek()?.is_some_and(|b| b != b']') {
            let _ = rows.release()?;
            return Err(scanner.broken("a comma is missing."));
        }
    }
    if !stopped {
        let _ = rows.release()?;
    }
    Ok(rows.fields.report())
}

/// Where the rows seem to be: the first array of objects, not too deep.
pub(super) fn find_rows(text: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return first_array(text);
    };
    fn find(value: &serde_json::Value, path: &mut Vec<String>) -> bool {
        let Some(object) = value.as_object() else {
            return false;
        };
        for (name, value) in object {
            path.push(name.clone());
            let is_rows = |items: &Vec<serde_json::Value>| {
                items.first().is_some_and(serde_json::Value::is_object)
            };
            if value.as_array().is_some_and(is_rows) || (path.len() < 4 && find(value, path)) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    find(&value, &mut path);
    path
}

/// The same for the start of a file that is too long to read as a whole.
fn first_array(text: &str) -> Vec<String> {
    let mut path: Vec<String> = Vec::new();
    let mut rest = text;
    let mut name = None;
    while path.len() < 5 {
        rest = rest.trim_start();
        let Some(first) = rest.chars().next() else {
            return Vec::new();
        };
        match first {
            '{' => {
                path.extend(name.take());
                rest = &rest[1..];
            }
            '[' => {
                let is_rows = rest[1..].trim_start().starts_with('{');
                if is_rows {
                    path.extend(name.take());
                    return path;
                }
                let mut values = serde_json::Deserializer::from_str(rest).into_iter::<&RawValue>();
                if !matches!(values.next(), Some(Ok(_))) {
                    return Vec::new();
                }
                rest = &rest[values.byte_offset()..];
                name = None;
            }
            '}' => {
                path.pop();
                rest = &rest[1..];
            }
            ',' | ':' => rest = &rest[1..],
            _ => {
                let mut values = serde_json::Deserializer::from_str(rest).into_iter::<&RawValue>();
                let Some(Ok(value)) = values.next() else {
                    return Vec::new();
                };
                let value = value.get();
                rest = rest[values.byte_offset()..].trim_start();
                name = match rest.starts_with(':') {
                    true => serde_json::from_str(value).ok(),
                    false => None,
                };
            }
        }
    }
    Vec::new()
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

    fn format(path: &[&str], flatten: bool) -> InputFormat {
        InputFormat::Json(JsonInput {
            path: path.iter().map(|name| (*name).to_owned()).collect(),
            flatten,
        })
    }

    #[test]
    fn an_array_of_objects() {
        let text = br#"[
            {"id": 12345678901234567890.10, "a": {"b": "x\ny", "c": {}}, "t": true},
            {"t": null, "late": [1, {"q" : 2}], "id": "007"}
        ]"#;
        let sample = sample_text(text, &format(&[], true)).unwrap();
        assert_eq!(sample.columns, ["id", "a.b", "a.c", "t", "late"]);
        assert_eq!(
            rows(&sample),
            [
                [
                    Some("12345678901234567890.10"),
                    Some("x\ny"),
                    Some("{}"),
                    Some("true"),
                    None
                ],
                [Some("007"), None, None, None, Some("[1,{\"q\":2}]")],
            ]
        );
        assert_eq!(sample.rows[1].line, 3);
        let sample = sample_text(text, &format(&[], false)).unwrap();
        assert_eq!(sample.columns, ["id", "a", "t", "late"]);
        assert_eq!(sample.rows[0].get(1).0, r#"{"b":"x\ny","c":{}}"#);
    }

    #[test]
    fn lines_with_one_that_is_broken() {
        let text = b"{\"a\": 1}\n{\"a\": \n{\"a\": 3}\n\n[4, 5]\n6";
        let sample = sample_text(text, &format(&[], true)).unwrap();
        assert_eq!(sample.bad.len(), 1, "{sample:?}");
        assert_eq!(sample.bad[0].0, 2);
    }

    #[test]
    fn rows_deeper_in_the_file() {
        let text = br#"{"meta": {"n": [1, 2]}, "data": {"items": [{"a": 1}, {"a": 2}]}, "z": 1}"#;
        let text_str = std::str::from_utf8(text).unwrap();
        assert_eq!(find_rows(text_str), ["data", "items"]);
        assert_eq!(find_rows(&text_str[..60]), ["data", "items"]);
        let sample = sample_text(text, &format(&["data", "items"], true)).unwrap();
        assert_eq!(rows(&sample), [[Some("1")], [Some("2")]]);
        assert!(sample_text(text, &format(&["data", "no"], true)).is_err());
    }

    #[test]
    fn says_where_an_array_breaks() {
        for text in [
            "[{\"a\": 1}\n{\"a\": 2}]",
            "[{\"a\": 1},\n{\"a\": }]",
            "[{\"a\": 1},\n",
        ] {
            let error = sample_text(text.as_bytes(), &format(&[], true)).unwrap_err();
            assert!(error.message.contains("Line 2"), "{error}");
        }
    }

    #[test]
    fn fields_that_come_late_are_counted() {
        let mut text = "{\"a\": 1}\n".repeat(super::super::SEARCHED);
        text.push_str("{\"a\": 1, \"b\": 2}\n");
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), text).unwrap();
        let report = super::super::read(file.path(), &format(&[], true), &mut |_| {
            Ok(ControlFlow::Continue(()))
        });
        assert_eq!(report.unwrap().unknown_fields, [("b".to_owned(), 1)]);
    }
}
