//! JSON as text. Nothing here changes a value: numbers keep all their digits,
//! and names that appear twice stay.

use serde::de::IgnoredAny;

/// Deeper values are shown as text instead of a tree.
const MAX_DEPTH: usize = 100;

/// Says what is wrong with the text, and where.
pub fn check(text: &str) -> Result<(), String> {
    match serde_json::from_str::<IgnoredAny>(text) {
        Ok(_) => Ok(()),
        Err(error) => {
            let message = error.to_string();
            let message = message.split(" at line ").next().unwrap_or(&message);
            Err(format!(
                "Line {}, column {}: {message}.",
                error.line(),
                error.column()
            ))
        }
    }
}

/// The parts of valid JSON without the space between them.
fn parts(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        rest = rest.trim_start_matches([' ', '\n', '\r', '\t']);
        let first = *rest.as_bytes().first()?;
        let end = match first {
            b'{' | b'}' | b'[' | b']' | b',' | b':' => 1,
            b'"' => {
                let bytes = rest.as_bytes();
                let mut end = 1;
                while end < bytes.len() && bytes[end] != b'"' {
                    end += if bytes[end] == b'\\' { 2 } else { 1 };
                }
                (end + 1).min(rest.len())
            }
            _ => rest
                .find(|c: char| " \n\r\t{}[],:\"".contains(c))
                .unwrap_or(rest.len()),
        };
        let (part, after) = rest.split_at(end);
        rest = after;
        Some(part)
    })
}

/// Valid JSON with each value on a line of its own.
pub fn format(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut depth = 0;
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    let mut parts = parts(text).peekable();
    while let Some(part) = parts.next() {
        match part {
            "{" | "[" => {
                out.push_str(part);
                match parts.peek() {
                    Some(&("}" | "]")) => out.push_str(parts.next().unwrap_or_default()),
                    _ => {
                        depth += 1;
                        line(&mut out, depth);
                    }
                }
            }
            "}" | "]" => {
                depth = depth.saturating_sub(1);
                line(&mut out, depth);
                out.push_str(part);
            }
            "," => {
                out.push(',');
                line(&mut out, depth);
            }
            ":" => out.push_str(": "),
            _ => out.push_str(part),
        }
    }
    out
}

/// Valid JSON without any space that isn't needed.
pub fn compact(text: &str) -> String {
    parts(text).collect()
}

/// A line of JSON shown as a tree. Lines follow in the order of the text;
/// those inside a value have a larger depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonLine {
    pub depth: usize,
    /// The name in an object or the place in an array, empty at the top.
    pub key: String,
    /// The value as it is written. `None` if it has lines of its own.
    pub value: Option<String>,
    /// How many values are inside.
    pub children: usize,
    pub is_array: bool,
}

/// Valid JSON as a tree with at most `limit` lines, and whether that is all of
/// it. `None` if it is nested too deeply.
pub fn tree(text: &str, limit: usize) -> Option<(Vec<JsonLine>, bool)> {
    struct Open {
        line: usize,
        is_array: bool,
    }
    let mut lines: Vec<JsonLine> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut name: Option<String> = None;
    let mut parts = parts(text).peekable();
    while let Some(part) = parts.next() {
        match part {
            "," | ":" => continue,
            "}" | "]" => {
                open.pop();
                continue;
            }
            _ => {}
        }
        if part.starts_with('"') && parts.peek() == Some(&":") {
            let text = serde_json::from_str(part).unwrap_or_else(|_| part.to_owned());
            name = Some(text);
            continue;
        }
        if lines.len() >= limit {
            return Some((lines, false));
        }
        let key = match open.last() {
            Some(parent) => {
                let line = &mut lines[parent.line];
                line.children += 1;
                match parent.is_array {
                    true => (line.children - 1).to_string(),
                    false => name.take().unwrap_or_default(),
                }
            }
            None => String::new(),
        };
        let is_open = matches!(part, "{" | "[");
        lines.push(JsonLine {
            depth: open.len(),
            key,
            value: (!is_open).then(|| part.to_owned()),
            children: 0,
            is_array: part == "[",
        });
        if is_open {
            if open.len() >= MAX_DEPTH {
                return None;
            }
            open.push(Open {
                line: lines.len() - 1,
                is_array: part == "[",
            });
        }
    }
    Some((lines, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str =
        r#"{"a": 1.10, "a":[ ], "b":[true,{"x\"":"y, {z}"}, 12345678901234567890123]}"#;

    #[test]
    fn formats_without_changing_values() {
        let formatted = format(TEXT);
        assert_eq!(
            formatted,
            "{\n  \"a\": 1.10,\n  \"a\": [],\n  \"b\": [\n    true,\n    {\n      \"x\\\"\": \
             \"y, {z}\"\n    },\n    12345678901234567890123\n  ]\n}"
        );
        assert_eq!(compact(&formatted), compact(TEXT));
        assert_eq!(format(" null "), "null");
        assert!(check(&formatted).is_ok());
    }

    #[test]
    fn says_what_is_wrong() {
        assert_eq!(
            check("[1,\n2,]").unwrap_err(),
            "Line 2, column 3: expected value."
        );
        assert!(check("").is_err() && check("{} x").is_err());
    }

    #[test]
    fn shows_a_tree() {
        let (lines, is_whole) = tree(TEXT, 100).unwrap();
        assert!(is_whole);
        let text: Vec<_> = lines
            .iter()
            .map(|line| {
                let value = line.value.clone().unwrap_or(format!("({})", line.children));
                format!("{} {} {value}", line.depth, line.key)
            })
            .collect();
        assert_eq!(
            text,
            [
                "0  (3)",
                "1 a 1.10",
                "1 a (0)",
                "1 b (3)",
                "2 0 true",
                "2 1 (1)",
                "3 x\" \"y, {z}\"",
                "2 2 12345678901234567890123",
            ]
        );
        assert_eq!(tree(TEXT, 3).unwrap().0.len(), 3);
        assert!(!tree(TEXT, 3).unwrap().1);
        assert_eq!(tree(&"[".repeat(5000), 9999), None);
    }
}
