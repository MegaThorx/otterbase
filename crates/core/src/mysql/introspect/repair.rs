//! MySQL garbles some texts in its `information_schema`. What is wrong there
//! would be wrong in everything that is written from it.

use std::{collections::HashMap, ops::Range};

use crate::{Rows, Session, mysql::dialect::MySqlDialect};

/// The bodies of triggers, routines, and events that came out wrong, and how
/// they really are.
pub(super) type Repaired = HashMap<String, String>;

/// An expression in which each byte beyond ASCII was taken for a character of
/// `latin1`, as it should be.
pub(super) fn decoded(text: &str) -> Option<String> {
    if text.is_ascii() {
        return None;
    }
    let bytes = text.chars().map(|c| match c {
        '\0'..='\u{ff}' => Some(c as u8),
        _ => WINDOWS
            .chars()
            .position(|other| other == c)
            .map(|at| 0x80 + at as u8),
    });
    String::from_utf8(bytes.collect::<Option<Vec<u8>>>()?).ok()
}

/// What `latin1` has from 0x80 to 0x9f. Those that stand for nothing keep their
/// number.
const WINDOWS: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";

/// Names in quotes, with them.
fn names(sql: &str) -> impl Iterator<Item = Range<usize>> {
    crate::dialect::tokens(sql, crate::Dialect::lex_rules(&MySqlDialect))
        .map(|token| token.range)
        .filter(|range| sql[range.clone()].starts_with(['`', '"']))
}

/// Whether there may be names with a quote in them. They never come out right,
/// so none can look as if it did, and after most of them another name follows
/// where none can.
fn is_suspicious(body: &str) -> bool {
    names(body).any(|name| {
        let quote = &body[name.start..=name.start];
        let count = body[name.clone()].matches(quote).count();
        let next = body[name.end..].chars().next();
        count != 2
            || next.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '`' | '"'))
    })
}

/// How a name with quotes in it comes out: without doubling them, and with some
/// of its start and end once more.
fn garbled(name: &str) -> Option<String> {
    let quote = name.chars().next()?;
    let inner = name.get(1..name.len().checked_sub(1)?)?;
    let twice = format!("{quote}{quote}");
    let count = inner.matches(&twice).count();
    if count == 0 {
        return None;
    }
    let start = name.get(..=count)?;
    let end = name.get(name.len() - count - 1..)?;
    Some(format!(
        "{start}{}{end}",
        inner.replace(&twice, &quote.to_string())
    ))
}

/// The body as it is in the whole definition. `None` if it isn't found there.
fn repaired(body: &str, definition: &str) -> Option<String> {
    let mut wrong: Vec<(String, &str)> = names(definition)
        .map(|name| &definition[name])
        .filter_map(|name| Some((garbled(name)?, name)))
        .collect();
    wrong.sort_by_key(|(garbled, _)| std::cmp::Reverse(garbled.len()));
    let mut sql = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(c) = rest.chars().next() {
        let found = wrong
            .iter()
            .find(|(garbled, _)| rest.starts_with(&**garbled));
        let (skipped, right) = match found {
            Some((garbled, name)) => (garbled.len(), *name),
            None => (c.len_utf8(), &rest[..c.len_utf8()]),
        };
        sql.push_str(right);
        rest = &rest[skipped..];
    }
    definition.contains(&sql).then_some(sql)
}

/// Asks for the definition of whatever looks wrong. `cells` are those of the
/// schema, the name, and the body.
pub(super) async fn repair(
    session: &Session,
    rows: &Rows,
    cells: [usize; 3],
    kind: impl Fn(crate::Row<'_>) -> &'static str,
    all: &mut Repaired,
) {
    for row in rows.iter() {
        let [schema, name, body] = cells.map(|cell| row.text(cell));
        if !is_suspicious(body) {
            continue;
        }
        let name = crate::Dialect::qualified_name(&MySqlDialect, schema, name);
        // Without the right to see it, the text stays as it is.
        let Ok(found) = session
            .fetch(&format!("show create {} {name}", kind(row)))
            .await
        else {
            continue;
        };
        let mut columns = found.columns().iter();
        let at = columns.position(|column| {
            column.name.starts_with("Create ") || column.name == "SQL Original Statement"
        });
        let definition = at.and_then(|at| found.iter().next()?.string(at));
        if let Some(sql) = definition.and_then(|definition| repaired(body, &definition)) {
            all.insert(body.to_owned(), sql);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_quotes_are_repaired() {
        // Both as MySQL 8.4 gives them.
        for (right, wrong) in [
            ("new.````", "new.`````"),
            ("new.```a`, new.`b```", "new.```aa`, new.`bb```"),
            (
                "new.`a``b``c`, new.`x`` ``y`",
                "new.`a`a`b`c`c`, new.`x`x` `y`y`",
            ),
            ("new.`aü``üb`", "new.`aaü`übb`"),
        ] {
            let definition = format!("CREATE TRIGGER `t``r` ... SET @a = {right}");
            let wrong = format!("SET @a = {wrong}");
            assert!(is_suspicious(&wrong), "{wrong}");
            assert_eq!(
                repaired(&wrong, &definition).unwrap(),
                format!("SET @a = {right}")
            );
        }
        assert!(!is_suspicious("select `a`.`b`, '`' from `c` -- `d"));
        assert_eq!(repaired("select 1", "create something else"), None);
    }

    #[test]
    fn expressions_are_decoded() {
        assert_eq!(decoded("(`Ã¼.x` > 0)").as_deref(), Some("(`ü.x` > 0)"));
        assert_eq!(decoded("'â‚¬'").as_deref(), Some("'€'"));
        // Neither is one that is right.
        assert_eq!(decoded("`ü.x`"), None);
        assert_eq!(decoded("`日本`"), None);
        assert_eq!(decoded("a + 1"), None);
        assert_eq!(WINDOWS.chars().count(), 32);
    }
}
