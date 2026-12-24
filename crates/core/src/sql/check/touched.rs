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
    /// Databases that `use` names.
    used: HashSet<String>,
    /// How strict the server is, with MySQL's `sql_mode`.
    modes: bool,
    /// The same, and it may read SQL in another way than we do.
    reading: bool,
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

/// The same for MySQL and MariaDB, where only temporary tables belong to a
/// session, and nothing about tables can be rolled back.
const MYSQL_HARMLESS: &[&str] = &[
    "analyze",
    "begin",
    "cache",
    "check",
    "checksum",
    "commit",
    "deallocate",
    "delete",
    "delimiter",
    "desc",
    "describe",
    "do",
    "explain",
    "flush",
    "grant",
    "handler",
    "help",
    "insert",
    "kill",
    "load",
    "lock",
    "optimize",
    "prepare",
    "purge",
    "release",
    "repair",
    "replace",
    "revoke",
    "rollback",
    "savepoint",
    "select",
    "set",
    "show",
    "start",
    "table",
    "truncate",
    "unlock",
    "update",
    "values",
    "with",
    "xa",
];
const MYSQL_NAMED: &[&str] = &["create", "alter", "drop", "rename"];
/// Modes that change how SQL is read.
const MYSQL_READING: &[&str] = &[
    "ansi",
    "no_backslash_escapes",
    "db2",
    "maxdb",
    "mssql",
    "mysql323",
    "mysql40",
    "oracle",
    "postgresql",
];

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
        if dialect.lex_rules().mysql {
            for statement in statements {
                touched.add_mysql(&sql[statement.body.clone()], dialect, true);
            }
            // The session says by itself which database it is in.
            touched.used.clear();
            return touched;
        }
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
        if dialect.lex_rules().mysql {
            return self.add_mysql(statement, dialect, false);
        }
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

    fn add_mysql(&mut self, statement: &str, dialect: &dyn Dialect, only_session: bool) {
        let tokens: Vec<_> = tokens(statement, dialect.lex_rules())
            .filter(|token| token.kind != TokenKind::Comment)
            .map(|token| (token.kind, &statement[token.range]))
            .collect();
        for (kind, text) in &tokens {
            // `/*!40101 set … */` runs as well.
            if *kind == TokenKind::Symbol && text.starts_with("/*") {
                let inner = text.trim_start_matches(['/', '*', '!', 'M', 'm']);
                let inner = inner.trim_start_matches(|c: char| c.is_ascii_digit());
                let inner = inner.strip_suffix("*/").unwrap_or(inner);
                if !inner.contains("/*") {
                    self.add_mysql(inner, dialect, only_session);
                }
            }
        }
        let word = |ix: usize| {
            let text = tokens.get(ix).map_or("", |(_, text)| text);
            text.to_ascii_lowercase()
        };
        let first = word(0);
        if first == "set" {
            let lower = statement.to_ascii_lowercase();
            if lower.contains("sql_mode") {
                self.modes = true;
                let mut texts = tokens.iter().filter(|(kind, _)| *kind == TokenKind::String);
                // It can come from anywhere, such as a variable.
                let is_plain = texts.next().is_some() && !lower.contains('(');
                self.reading |= !is_plain || MYSQL_READING.iter().any(|mode| lower.contains(mode));
            }
            return;
        }
        if first == "use" {
            if let Some((kind, text)) = tokens.get(1) {
                self.used.insert(match kind {
                    TokenKind::QuotedIdentifier => unquote(text),
                    _ => (*text).to_owned(),
                });
            }
            return;
        }
        // MariaDB runs whole programs with `begin not atomic`.
        let is_program = first == "begin" && word(1) == "not";
        let is_harmless = MYSQL_HARMLESS.contains(&first.as_str()) || ["", "("].contains(&&*first);
        if (is_harmless && !is_program) || first.starts_with("/*") {
            return;
        }
        if !MYSQL_NAMED.contains(&first.as_str()) {
            self.everything = true;
            return;
        }
        if only_session && !(1..4).any(|ix| word(ix) == "temporary") {
            return;
        }
        for (kind, text) in &tokens[1..] {
            match kind {
                TokenKind::Word => self.names.insert(text.to_lowercase()),
                TokenKind::QuotedIdentifier => self.names.insert(unquote(text).to_lowercase()),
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
        self.used.extend(other.used.iter().cloned());
        self.modes |= other.modes;
        self.reading |= other.reading;
    }

    /// Whether the server may read SQL in another way than we do.
    pub(super) fn reading(&self) -> bool {
        self.reading
    }

    pub(super) fn grouping(&self) -> bool {
        self.modes || self.everything
    }

    pub(super) fn has(&self, name: &str) -> bool {
        // On MySQL, all of them are in lower case.
        self.everything || self.names.contains(name) || self.names.contains(&name.to_lowercase())
    }

    /// Whether names may be looked for elsewhere than in `known`.
    pub(super) fn path(&self, known: Option<&[String]>) -> bool {
        let is_known = |name: &String| known.is_some_and(|known| known == [name.as_str()]);
        self.everything || self.path || !self.used.iter().all(is_known)
    }
}
