//! Finds out what part of a statement an error is about. The server only gives
//! hints: the text that follows, or a name.

use super::dialect::RULES;
use crate::{
    QueryError,
    dialect::{TokenKind, tokens},
};

/// The server quotes at most this many characters of what follows.
const QUOTED: usize = 80;

/// The offset in bytes, if the message is clear enough.
pub(super) fn find(error: &QueryError, statement: &str) -> Option<usize> {
    let (_, message) = error.message.split_once("): ")?;
    match error.code.as_deref()? {
        // A syntax error, which is where the quoted text starts.
        "1064" | "1149" => rest(message, statement),
        // Unknown columns, tables, functions, and the like.
        "1051" | "1052" | "1054" | "1091" | "1109" | "1146" | "1305" | "1582" | "1630" | "4161" => {
            named(message, statement)
        }
        _ => None,
    }
}

fn rest(message: &str, statement: &str) -> Option<usize> {
    let (_, message) = message.split_once("near '")?;
    let (text, line) = message.rsplit_once("' at line ")?;
    if text.is_empty() {
        return Some(statement.trim_end().len());
    }
    if text.chars().count() < QUOTED
        && let Some(start) = statement
            .trim_end()
            .strip_suffix(text.trim_end())
            .map(str::len)
    {
        return Some(start);
    }
    let line: usize = line.trim().parse().ok()?;
    let line_start = match line {
        0 | 1 => 0,
        _ => statement.match_indices('\n').nth(line - 2)?.0 + 1,
    };
    let found = statement[line_start..].find(text)?;
    Some(line_start + found)
}

/// The only place that has the name the message quotes.
fn named(message: &str, statement: &str) -> Option<usize> {
    let quoted = message.split('\'').nth(1);
    let name = match quoted {
        Some(name) => name,
        // `FUNCTION shop.total does not exist`
        None => message.split(' ').nth(1)?,
    };
    let name = name.rsplit('.').next()?;
    let mut places = tokens(statement, &RULES).filter(|token| {
        let text = &statement[token.range.clone()];
        match token.kind {
            TokenKind::Word => text.eq_ignore_ascii_case(name),
            TokenKind::QuotedIdentifier => {
                let text = text.trim_matches('`').replace("``", "`");
                text.eq_ignore_ascii_case(name)
            }
            _ => false,
        }
    });
    let first = places.next()?;
    places.next().is_none().then_some(first.range.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(code: &str, message: &str, statement: &str, expected: Option<&str>) {
        let error = QueryError {
            message: format!("ERROR {code} (42000): {message}"),
            code: Some(code.to_owned()),
            offset: None,
            ..QueryError::default()
        };
        let found = find(&error, statement).map(|offset| &statement[offset..]);
        assert_eq!(found, expected);
    }

    #[test]
    fn syntax_errors() {
        let near = |text: &str, line| {
            format!(
                "You have an error in your SQL syntax; check the manual that corresponds to your \
                 MySQL server version for the right syntax to use near '{text}' at line {line}"
            )
        };
        check("1064", &near("frm t", 1), "select 'é' frm t", Some("frm t"));
        check("1064", &near("", 1), "select", Some(""));
        // The first `x` isn't meant, but the one everything ends with.
        check("1064", &near("x", 1), "select x x x", Some("x"));
        check("1064", &near("'a' b", 2), "select\n'a' b", Some("'a' b"));
        let long = format!("select a\nfrom {}", "abc ".repeat(40));
        let quoted: String = long[14..].chars().take(80).collect();
        check("1064", &near(&quoted, 2), &long, Some(&long[14..]));
    }

    #[test]
    fn names() {
        let sql = "select o.id, `Totl` from t o";
        check(
            "1054",
            "Unknown column 'o.totl' in 'field list'",
            sql,
            Some("`Totl` from t o"),
        );
        check("1146", "Table 'shop.t' doesn't exist", sql, Some("t o"));
        check(
            "1305",
            "FUNCTION shop.f does not exist",
            "select f(1)",
            Some("f(1)"),
        );
        let twice = "select a, a from t";
        check("1054", "Unknown column 'a' in 'field list'", twice, None);
        check("1062", "Duplicate entry 'a' for key 't.a'", sql, None);
    }
}
