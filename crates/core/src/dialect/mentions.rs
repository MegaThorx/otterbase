use std::ops::Range;

use super::lexer::{LexRules, TokenKind, tokens};

/// A place in a text where a name stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    pub range: Range<usize>,
    /// Counted from 1.
    pub line: usize,
    /// The whole line, without the space around it.
    pub text: String,
}

/// Where `sql` mentions an object with this name, also inside of string
/// literals, which may hold SQL as well, but not in comments. With `schema`,
/// places that name another schema don't count.
pub fn mentions(sql: &str, rules: &LexRules, name: &str, schema: Option<&str>) -> Vec<Mention> {
    let mut found = Vec::new();
    if !name.is_empty() && rules.mysql {
        // There, the server decides which cases are the same. Lower case takes
        // as many bytes, so the places stay right.
        let lower = |text: &str| text.to_ascii_lowercase();
        let schema = schema.map(lower);
        let (sql, name) = (lower(sql), lower(name));
        search(&sql, 0, rules, &name, schema.as_deref(), &mut found);
    } else if !name.is_empty() {
        search(sql, 0, rules, name, schema, &mut found);
    }
    let mut line = 1;
    let mut counted = 0;
    let found = found.into_iter().map(|range| {
        line += sql[counted..range.start].matches('\n').count();
        counted = range.start;
        let start = sql[..range.start].rfind('\n').map_or(0, |ix| ix + 1);
        let end = sql[range.end..]
            .find('\n')
            .map_or(sql.len(), |ix| range.end + ix);
        Mention {
            line,
            text: sql[start..end].trim().to_owned(),
            range,
        }
    });
    found.collect()
}

fn search(
    sql: &str,
    offset: usize,
    rules: &LexRules,
    name: &str,
    schema: Option<&str>,
    found: &mut Vec<Range<usize>>,
) {
    // The two tokens before, as names: `schema` and `.`.
    let mut before = [None, None];
    for token in tokens(sql, rules) {
        let text = &sql[token.range.clone()];
        let word = match token.kind {
            TokenKind::Comment => continue,
            TokenKind::Word => Some(text.to_lowercase()),
            // Without its end, nobody knows what the name is.
            TokenKind::QuotedIdentifier if !token.finished => None,
            TokenKind::QuotedIdentifier => {
                let mut inner = text.chars();
                let quote = (inner.next(), inner.next_back()).1.unwrap_or('"');
                let twice = [quote, quote].iter().collect::<String>();
                Some(inner.as_str().replace(&twice, &quote.to_string()))
            }
            TokenKind::String => {
                in_string(text, offset + token.range.start, rules, name, schema, found);
                None
            }
            _ => Some(text.to_owned()),
        };
        let elsewhere = match (&before, schema) {
            ([Some(qualifier), Some(dot)], Some(schema)) => dot == "." && qualifier != schema,
            _ => false,
        };
        if word.as_deref() == Some(name) && !elsewhere {
            found.push(offset + token.range.start..offset + token.range.end);
        }
        before = [before[1].take(), word];
    }
}

fn in_string(
    text: &str,
    offset: usize,
    rules: &LexRules,
    name: &str,
    schema: Option<&str>,
    found: &mut Vec<Range<usize>>,
) {
    if let Some(rest) = text.strip_prefix('$') {
        // The body of a routine: code again.
        let tag = rest.find('$').map_or(text.len(), |ix| ix + 2);
        let end = text.len().saturating_sub(tag).max(tag);
        if let Some(body) = text.get(tag..end) {
            search(body, offset + tag, rules, name, schema, found);
        }
        return;
    }
    let is_part = |c: char| c.is_alphanumeric() || c == '_';
    for (start, part) in text.match_indices(name) {
        let end = start + part.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        let elsewhere = schema.is_some_and(|schema| {
            qualifier(&text[..start]).is_some_and(|other| !other.eq_ignore_ascii_case(schema))
        });
        if !before.is_some_and(is_part) && !after.is_some_and(is_part) && !elsewhere {
            found.push(offset + start..offset + end);
        }
    }
}

/// The schema that a string names right before an object: `shop` for
/// `from "shop"."`. `None` if there is none, or if it is only filled in later,
/// as in `%I.`.
fn qualifier(before: &str) -> Option<&str> {
    let quotes = ['"', '`'];
    let before = before.strip_suffix(quotes).unwrap_or(before).trim_end();
    let before = before.strip_suffix('.')?.trim_end();
    if let Some(inner) = before.strip_suffix(quotes) {
        return Some(&inner[inner.rfind(quotes)? + 1..]);
    }
    let is_part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    let name = &before[before.trim_end_matches(is_part).len()..];
    let is_placeholder = before[..before.len() - name.len()].ends_with('%');
    (!name.is_empty() && !is_placeholder).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dialect as _, postgres::PostgresDialect};

    fn lines(sql: &str, name: &str, schema: Option<&str>) -> Vec<usize> {
        let found = mentions(sql, PostgresDialect.lex_rules(), name, schema);
        for mention in &found {
            assert!(
                sql[mention.range.clone()]
                    .to_lowercase()
                    .contains(&name.to_lowercase())
            );
        }
        found.into_iter().map(|mention| mention.line).collect()
    }

    #[test]
    fn finds_names_as_the_server_reads_them() {
        let sql = "select * from Orders;\n-- orders\nselect orders_2, \"orders\";\n\"Orders\"";
        assert_eq!(lines(sql, "orders", None), [1, 3]);
        assert_eq!(lines(sql, "Orders", None), [4]);
        assert!(lines(sql, "", None).is_empty());
    }

    #[test]
    fn another_schema_is_another_object() {
        let sql = "shop.orders\nother.orders\norders\n\"shop\" . orders\norders.id";
        assert_eq!(lines(sql, "orders", Some("shop")), [1, 3, 4, 5]);
        assert_eq!(lines(sql, "orders", None), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn another_schema_is_another_object_in_strings_too() {
        let sql = "'analyze other.orders'\n'analyze shop.orders'\n'orders'\n\
                   'from \"other\".\"orders\"'\n'from \"shop\" . \"orders\"'\n\
                   format('from %I.orders', x)\nformat('from %1$I.orders', x)\n\
                   'the end. orders'\n'from db.SHOP.orders o, other.orders'";
        assert_eq!(lines(sql, "orders", Some("shop")), [2, 3, 5, 6, 7, 9]);
        assert_eq!(lines(sql, "orders", None), [1, 2, 3, 4, 5, 6, 7, 8, 9, 9]);
    }

    #[test]
    fn looks_into_strings_and_bodies() {
        let sql = "create function f() as $x$\n  begin\n    -- orders\n    \
                   execute 'select from orders';\n    perform orders;\n  end\n$x$; 'reorders'";
        assert_eq!(lines(sql, "orders", None), [4, 5]);
        let found = mentions(sql, PostgresDialect.lex_rules(), "orders", None);
        assert_eq!(found[1].text, "perform orders;");
        for odd in ["$x$ orders", "$", "$x", "'orders", "\"", "\"é"] {
            lines(odd, "orders", None);
        }
    }
}
