use std::collections::HashSet;

use crate::{
    dialect::{Dialect, Statement, TokenKind, tokens},
    sql::analysis::unquote,
};

/// What a script changes about the names it uses. The catalog can't know about
/// a table that the script itself creates, or that only one session sees.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Touched {
    names: HashSet<String>,
    /// Anything may have changed, for example by a procedure.
    everything: bool,
    /// Names without a schema may be looked for elsewhere.
    path: bool,
}

/// These change no names, or only for themselves.
const HARMLESS: &[&str] = &[
    "select",
    "insert",
    "update",
    "delete",
    "merge",
    "values",
    "table",
    "with",
    "explain",
    "show",
    "begin",
    "start",
    "commit",
    "end",
    "savepoint",
    "release",
    "analyze",
    "vacuum",
    "checkpoint",
    "declare",
    "fetch",
    "move",
    "close",
    "listen",
    "notify",
    "unlisten",
    "lock",
    "truncate",
    "cluster",
    "reindex",
    "grant",
    "revoke",
    "comment",
    "copy",
    "prepare",
    "deallocate",
    "refresh",
];
/// These change what they name, and nothing else.
const NAMED: &[&str] = &["create", "alter", "drop"];

impl Touched {
    /// Reads a whole script, whatever the order of its statements: people run
    /// them one by one, not always from top to bottom.
    pub fn of(sql: &str, statements: &[Statement], dialect: &dyn Dialect) -> Self {
        let mut touched = Self::default();
        for statement in statements {
            touched.add(&sql[statement.body.clone()], dialect);
        }
        touched
    }

    /// What only the session itself knows after all of it was committed. The
    /// rest can be seen by everybody then.
    pub fn of_session(sql: &str, statements: &[Statement], dialect: &dyn Dialect) -> Self {
        let mut touched = Self::default();
        for statement in statements {
            let text = &sql[statement.body.clone()];
            let words: Vec<_> = tokens(text, dialect.lex_rules())
                .filter(|token| token.kind == TokenKind::Word)
                .map(|token| text[token.range].to_ascii_lowercase())
                .collect();
            let first = words.first().map(String::as_str).unwrap_or_default();
            let is_temporary = || words.iter().any(|word| word.contains("temp"));
            let makes = NAMED.contains(&first) || HARMLESS.contains(&first);
            if !makes || is_temporary() || words.iter().any(|word| word == "set_config") {
                touched.add(text, dialect);
            }
        }
        touched
    }

    /// Also counts what this statement does.
    pub fn add(&mut self, statement: &str, dialect: &dyn Dialect) {
        let mut words = tokens(statement, dialect.lex_rules())
            .filter(|token| token.kind != TokenKind::Comment)
            .map(|token| (token.kind, &statement[token.range]));
        let Some((_, first)) = words.next() else {
            return;
        };
        let first = first.to_ascii_lowercase();
        let has = |word: &str| {
            let bytes = statement.as_bytes().windows(word.len());
            { bytes }.any(|part| part.eq_ignore_ascii_case(word.as_bytes()))
        };
        if HARMLESS.contains(&first.as_str()) || first == "(" {
            self.path |= has("set_config");
            // `select … into t`
            if !has("into") || first == "insert" || first == "merge" {
                return;
            }
        } else if first == "set" || first == "reset" {
            // The role changes what `$user` in the path means.
            let matters = ["path", "schema", "role", "authorization", "all"];
            self.path |= matters.iter().any(|word| has(word));
            return;
        } else if !NAMED.contains(&first.as_str()) || has("extension") {
            self.everything = true;
            return;
        }
        for (kind, text) in words {
            match kind {
                TokenKind::Word => self.names.insert(dialect.fold(text)),
                TokenKind::QuotedIdentifier => self.names.insert(unquote(text)),
                // `alter role … set search_path`, or a function's body
                _ => false,
            };
        }
    }

    /// Whether everything is as it was before.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Also counts what somebody else did, such as the session of a tab.
    pub fn extend(&mut self, other: &Self) {
        self.names.extend(other.names.iter().cloned());
        self.everything |= other.everything;
        self.path |= other.path;
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.everything || self.names.contains(name)
    }

    pub(super) fn path(&self) -> bool {
        self.everything || self.path
    }
}
