//! Mistakes that are certain although the statement can't be read as a whole.

use super::{Fix, Grammar, Problem, ProblemKind, closest};
use crate::dialect::{Dialect, Token, TokenKind, tokens};

/// Words that start the next part of a query, and are never names.
const CLAUSES: &[&str] = &[
    "from",
    "where",
    "group",
    "having",
    "order",
    "limit",
    "offset",
    "union",
    "intersect",
    "except",
    "returning",
];
const PARTS: &[&str] = &[
    "select",
    "from",
    "on",
    "where",
    "group",
    "having",
    "order",
    "returning",
    "values",
    "set",
];

pub(super) fn check(sql: &str, dialect: &dyn Dialect, grammar: &Grammar) -> Vec<Problem> {
    let tokens = tokens(sql, dialect.lex_rules()).filter(|token| token.kind != TokenKind::Comment);
    let tokens: Vec<Token> = tokens.collect();
    let text = |token: &Token| &sql[token.range.clone()];
    let mut problems = Vec::new();
    let is_run = |token: &Token| token.kind == TokenKind::Symbol && text(token).starts_with("/*");
    // Depending on the version of the server, there is more or less in it.
    if tokens.iter().any(is_run) {
        return problems;
    }
    let mut add = |range, message: &str, fixes| {
        problems.push(Problem {
            kind: ProblemKind::Syntax,
            range,
            message: message.to_owned(),
            fixes,
        });
    };

    // Whatever comes behind an open quote is lost.
    if let Some(open) = tokens.iter().find(|token| !token.finished) {
        let start = open.range.start;
        let line = sql[start..].lines().next().map_or(0, str::len);
        let message = match open.kind {
            TokenKind::String => "This text has no closing quote.",
            TokenKind::QuotedIdentifier => "This name has no closing quote.",
            _ => "This comment has no end.",
        };
        add(start..start + line, message, Vec::new());
        return problems;
    }
    let Some(first) = tokens.first() else {
        return problems;
    };
    let word = text(first).to_ascii_lowercase();
    if first.kind == TokenKind::Word && !grammar.statements.contains(&word.as_str()) {
        let fixes = closest(&word, grammar.statements.iter().copied());
        // Others may be the start of something we don't know.
        if !fixes.is_empty() {
            let upper = text(first).chars().all(char::is_uppercase);
            let fixes = fixes.into_iter().map(|word| {
                let word = match upper {
                    true => word.to_uppercase(),
                    false => word.to_owned(),
                };
                Fix::replace(format!("Change to {word}"), first.range.clone(), word)
            });
            let message = format!("No statement starts with “{}”.", text(first));
            add(first.range.clone(), &message, fixes.collect());
        }
        return problems;
    }

    let mut open: Vec<&Token> = Vec::new();
    for token in &tokens {
        match (token.kind, text(token)) {
            (TokenKind::Symbol, "(" | "[") => open.push(token),
            (TokenKind::Symbol, close @ (")" | "]")) => {
                let fits = |open: &str| (open == "(") == (close == ")");
                match open.last() {
                    Some(last) if fits(text(last)) => {
                        open.pop();
                    }
                    _ => {
                        let fix = Fix::replace("Remove it".into(), token.range.clone(), "");
                        let message =
                            format!("There is no opening parenthesis for this “{close}”.");
                        add(token.range.clone(), &message, vec![fix]);
                        return problems;
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(last) = open.last() {
        let close = if text(last) == "(" { ")" } else { "]" };
        let end = tokens.last().map_or(sql.len(), |token| token.range.end);
        let fix = Fix::insert(format!("Add “{close}” at the end"), end, close);
        add(
            last.range.clone(),
            "This parenthesis is never closed.",
            vec![fix],
        );
    }

    // The rest only holds for queries: elsewhere the same words mean more.
    let queries = [
        "select", "with", "insert", "replace", "update", "delete", "values",
    ];
    if !queries.contains(&word.as_str()) {
        return problems;
    }
    let is_word = |token: Option<&Token>, words: &[&str]| {
        token.is_some_and(|token| {
            token.kind == TokenKind::Word
                && words
                    .iter()
                    .any(|word| text(token).eq_ignore_ascii_case(word))
        })
    };
    let is = |token: Option<&Token>, symbol: &str| token.is_some_and(|token| text(token) == symbol);
    // MySQL and MariaDB don't agree about the others.
    let clauses = match grammar.mysql {
        Some(_) => &[
            "from", "where", "group", "having", "order", "limit", "union",
        ],
        None => CLAUSES,
    };
    // The part of a query we are in, for each open parenthesis.
    let mut parts = vec![""];
    for (ix, token) in tokens.iter().enumerate() {
        match text(token) {
            "(" => parts.push(""),
            ")" => {
                parts.pop();
            }
            _ => {}
        }
        let part = PARTS.iter().find(|part| is_word(Some(token), &[part]));
        if let (Some(part), Some(last)) = (part, parts.last_mut()) {
            *last = part;
        }
        let next = tokens.get(ix + 1);
        let before = ix.checked_sub(1).and_then(|ix| tokens.get(ix));
        // `t.from`, `as from`, `xmlelement(name from)`
        if is(before, ".") || is_word(before, &["as", "name"]) || is(next, ".") {
            continue;
        }
        let ends = next.is_none()
            || is(next, ")")
            || is(next, ",")
            || is(next, ";")
            || is_word(next, clauses);
        if !ends {
            continue;
        }
        let is_distinct_from = is_word(before, &["distinct"]);
        if text(token) == "," {
            let fix = Fix::replace("Remove the comma".into(), token.range.clone(), "");
            add(
                token.range.clone(),
                "Nothing follows this comma.",
                vec![fix],
            );
        } else if !is_distinct_from
            && match text(token).to_ascii_lowercase().as_str() {
                "where" | "having" | "from" => true,
                // Anywhere else, these can be the alias of a column.
                "and" | "or" => matches!(parts.last(), Some(&("where" | "having" | "on"))),
                "join" => matches!(parts.last(), Some(&("from" | "on"))),
                "by" => is_word(before, &["group", "order", "partition"]),
                _ => false,
            }
        {
            let message = format!("Something is missing after “{}”.", text(token));
            add(token.range.clone(), &message, Vec::new());
        }
    }
    problems
}
