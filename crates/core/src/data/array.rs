//! Arrays in the text form Postgres prints and reads, such as
//! `{1,NULL,"a, b"}` or `[0:1]={1,2}`.

/// An array, or one item of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArrayValue {
    Null,
    Item(String),
    List(Vec<ArrayValue>),
}

/// An array read from its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrayText {
    /// Set only if the array doesn't count from 1, such as `[0:1]`.
    pub bounds: Option<String>,
    pub items: Vec<ArrayValue>,
}

/// Reads an array whose items are divided by `delimiter`: a comma for every
/// built-in type but `box`. `None` if the text isn't an array.
pub fn parse_array(text: &str, delimiter: char) -> Option<ArrayText> {
    let (bounds, body) = match text.starts_with('[') {
        true => {
            let (bounds, body) = text.split_once('=')?;
            (Some(bounds.to_owned()), body)
        }
        false => (None, text),
    };
    let mut reader = Reader {
        rest: body,
        delimiter,
    };
    let items = reader.list(0)?;
    reader
        .rest
        .is_empty()
        .then_some(ArrayText { bounds, items })
}

/// Postgres itself allows six.
const MAX_DEPTH: usize = 16;

struct Reader<'a> {
    rest: &'a str,
    delimiter: char,
}

impl Reader<'_> {
    fn eat(&mut self, c: char) -> bool {
        match self.rest.strip_prefix(c) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn list(&mut self, depth: usize) -> Option<Vec<ArrayValue>> {
        if depth > MAX_DEPTH || !self.eat('{') {
            return None;
        }
        let mut items = Vec::new();
        if self.eat('}') {
            return Some(items);
        }
        loop {
            items.push(match self.rest.chars().next()? {
                '{' => ArrayValue::List(self.list(depth + 1)?),
                '"' => ArrayValue::Item(self.quoted()?),
                _ => self.plain()?,
            });
            if self.eat('}') {
                return Some(items);
            }
            if !self.eat(self.delimiter) {
                return None;
            }
        }
    }

    fn quoted(&mut self) -> Option<String> {
        let mut text = String::new();
        let mut chars = self.rest.char_indices().skip(1);
        while let Some((ix, c)) = chars.next() {
            match c {
                '"' => {
                    self.rest = &self.rest[ix + 1..];
                    return Some(text);
                }
                '\\' => text.push(chars.next()?.1),
                _ => text.push(c),
            }
        }
        None
    }

    fn plain(&mut self) -> Option<ArrayValue> {
        let end = self.rest.find([self.delimiter, '}', '{', '"'])?;
        let (text, rest) = self.rest.split_at(end);
        self.rest = rest;
        if text.is_empty() {
            return None;
        }
        Some(match text.eq_ignore_ascii_case("null") {
            true => ArrayValue::Null,
            false => ArrayValue::Item(text.replace('\\', "")),
        })
    }
}

/// Writes an array so that Postgres, and [`parse_array`], read the same items.
pub fn write_array(array: &ArrayText, delimiter: char) -> String {
    let mut out = String::new();
    if let Some(bounds) = &array.bounds {
        out.push_str(bounds);
        out.push('=');
    }
    write_list(&mut out, &array.items, delimiter);
    out
}

fn write_list(out: &mut String, items: &[ArrayValue], delimiter: char) {
    out.push('{');
    for (ix, item) in items.iter().enumerate() {
        if ix > 0 {
            out.push(delimiter);
        }
        match item {
            ArrayValue::Null => out.push_str("NULL"),
            ArrayValue::List(items) => write_list(out, items, delimiter),
            ArrayValue::Item(text) => {
                let special = |c: char| {
                    c == delimiter || c.is_whitespace() || matches!(c, '{' | '}' | '"' | '\\')
                };
                let quote =
                    text.is_empty() || text.contains(special) || text.eq_ignore_ascii_case("null");
                if !quote {
                    out.push_str(text);
                    continue;
                }
                out.push('"');
                out.push_str(&text.replace('\\', "\\\\").replace('"', "\\\""));
                out.push('"');
            }
        }
    }
    out.push('}');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str) -> ArrayValue {
        ArrayValue::Item(text.into())
    }

    #[test]
    fn reads_and_writes_the_same_text() {
        for text in [
            "{}",
            "{1,2,NULL}",
            r#"{"a, b","","null","say \"hi\"","back\\slash"," x "}"#,
            "{{1,2},{3,4}}",
            "[0:1]={7,8}",
            "[2:2][0:1]={{7,8}}",
        ] {
            let array = parse_array(text, ',').unwrap_or_else(|| panic!("{text}"));
            assert_eq!(write_array(&array, ','), text);
        }
        let boxes = parse_array("{(1,1),(0,0);(2,2),(1,1)}", ';').unwrap();
        assert_eq!(boxes.items, [item("(1,1),(0,0)"), item("(2,2),(1,1)")]);
    }

    #[test]
    fn keeps_null_and_the_word_apart() {
        let array = parse_array(r#"{NULL,"NULL"}"#, ',').unwrap();
        assert_eq!(array.items, [ArrayValue::Null, item("NULL")]);
    }

    #[test]
    fn refuses_what_is_not_an_array() {
        for text in [
            "", "{", "{1", "{1,}", "{,1}", "1", "{1}2", "{\"a}", "[0:1]", "{1{2}}",
        ] {
            assert_eq!(parse_array(text, ','), None, "{text}");
        }
        assert_eq!(parse_array(&"{".repeat(100_000), ','), None);
    }
}
