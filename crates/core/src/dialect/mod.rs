//! What differs between the SQL of different databases, as far as it can be
//! known without a server.

mod class;
mod lexer;
mod mentions;
mod redact;
mod split;

use crate::{TypeCategory, ddl::DdlWriter};

pub use class::StatementClass;
pub use lexer::{LexRules, Token, TokenKind, tokens};
pub use mentions::{Mention, mentions};
pub use redact::redact;
pub use split::{Statement, split, statement_at};

pub trait Dialect: Send + Sync + 'static {
    fn lex_rules(&self) -> &'static LexRules;

    /// Every keyword, lower case and sorted.
    fn keywords(&self) -> &'static [Keyword];

    /// Always quotes, so the result is safe whatever the name holds.
    fn quote_identifier(&self, name: &str) -> String;

    /// A string literal that is safe whatever the text holds.
    fn quote_literal(&self, text: &str) -> String;

    /// The statement, limited to some of its rows.
    fn page(&self, select: &str, limit: u64, offset: u64) -> String {
        // The line break keeps a trailing comment from swallowing the limit.
        format!("{select}\nlimit {limit} offset {offset}")
    }

    /// The category of a type, given its name as in [`ColumnInfo::type_name`].
    ///
    /// [`ColumnInfo::type_name`]: crate::ColumnInfo::type_name
    fn type_category(&self, type_name: &str) -> TypeCategory;

    /// What one statement does, judged by its text alone.
    fn classify(&self, statement: &str) -> StatementClass;

    /// Why a read-only session must not even send this statement, or `None` if
    /// it may. The server enforces read-only mode as well; this check catches
    /// what would switch that off, and gives a clearer answer.
    fn read_only_violation(&self, statement: &str) -> Option<String>;

    /// Writes the statements that create things, if that is supported.
    fn ddl(&self) -> Option<&'static dyn DdlWriter> {
        None
    }

    /// The name as it is if that is unambiguous, quoted otherwise.
    fn identifier(&self, name: &str) -> String {
        let plain = name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            && name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            && !self.needs_quotes(name);
        match plain {
            true => name.to_owned(),
            false => self.quote_identifier(name),
        }
    }

    /// Whether this keyword doesn't work as a name everywhere.
    fn needs_quotes(&self, word: &str) -> bool {
        self.keyword(word).is_some()
    }

    /// `schema.name`, always quoted.
    fn qualified_name(&self, schema: &str, name: &str) -> String {
        let name = self.quote_identifier(name);
        match schema.is_empty() {
            true => name,
            false => format!("{}.{name}", self.quote_identifier(schema)),
        }
    }

    fn keyword(&self, word: &str) -> Option<Keyword> {
        let word = word.to_ascii_lowercase();
        let keywords = self.keywords();
        let ix = keywords.binary_search_by(|keyword| keyword.word.cmp(&word));
        ix.ok().map(|ix| keywords[ix])
    }

    fn split(&self, sql: &str) -> Vec<Statement> {
        split(sql, self.lex_rules())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keyword {
    pub word: &'static str,
    /// Can't be used as a name without quotes.
    pub reserved: bool,
}
