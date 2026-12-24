//! What differs between the SQL of different databases, as far as it can be
//! known without a server.

mod class;
mod lexer;
mod mentions;
mod redact;
mod risk;
mod split;
mod vocabulary;

use serde::{Deserialize, Serialize};

use crate::{
    QueryError, ServerInfo, Storage, TypeCategory,
    catalog::{ObjectName, ObjectRef},
    compare::RowDialect,
    ddl::DdlWriter,
};

pub use class::StatementClass;
pub use lexer::{LexRules, Token, TokenKind, tokens};
pub use mentions::{Mention, mentions};
pub use redact::redact;
pub use risk::{Destruction, Risk, risks};
pub use split::{Statement, split, statement_at};
pub use vocabulary::Vocabulary;

pub trait Dialect: Send + Sync + 'static {
    fn lex_rules(&self) -> &'static LexRules;

    /// Every keyword, lower case and sorted.
    fn keywords(&self) -> &'static [Keyword];

    /// What completion offers besides keywords and the catalog.
    fn vocabulary(&self) -> &'static Vocabulary {
        &Vocabulary::EMPTY
    }

    /// Always quotes, so the result is safe whatever the name holds.
    fn quote_identifier(&self, name: &str) -> String;

    /// A string literal that is safe whatever the text holds.
    fn quote_literal(&self, text: &str) -> String;

    /// A value next to a column of its own type: in `INSERT`, in `SET`, or
    /// compared with it. Numbers and booleans can do without quotes. Never
    /// add a cast to the column's type, because a cast cuts text that is too
    /// long and rounds numbers without a word.
    fn literal(&self, _type_name: &str, text: &str) -> String {
        self.quote_literal(text)
    }

    /// The same for a value that was read, where a row can hold another kind of
    /// value than its column says. See [`RowBatch::storage`](crate::RowBatch::storage).
    fn stored_literal(&self, type_name: &str, text: &str, _storage: Storage) -> String {
        self.literal(type_name, text)
    }

    /// Whether an expression is a value like this, of the same kind and down to
    /// upper and lower case.
    fn holds(&self, expression: &str, type_name: &str, text: &str, _storage: Storage) -> String {
        self.prints(expression, type_name, text)
    }

    /// Whether `default` works in place of a value.
    fn has_default_keyword(&self) -> bool {
        true
    }

    /// Whether a column can hold different kinds of values, so that text alone
    /// doesn't say what a value is.
    fn has_dynamic_types(&self) -> bool {
        false
    }

    /// Text that is exactly what a result shows for this expression, unless it
    /// is NULL. A cast to text can differ, for example for booleans.
    fn printed(&self, expression: &str, _type_name: &str) -> String {
        format!("cast({expression} as char)")
    }

    /// What comes before the digits when bytes are written as hex.
    fn bytes_prefix(&self) -> &'static str {
        "\\x"
    }

    /// Whether what is [`printed`](Self::printed) is exactly this text, down to
    /// upper and lower case.
    fn prints(&self, expression: &str, type_name: &str, text: &str) -> String {
        let printed = self.printed(expression, type_name);
        format!("{printed} = {}", self.quote_literal(text))
    }

    /// Whether the server takes any text for a number, and reads 0 where there
    /// is none in it.
    fn guesses_numbers(&self) -> bool {
        false
    }

    /// Whether a value is NULL as a whole. `is null` alone is also true for
    /// some values that aren't, such as rows full of NULL.
    fn is_null(&self, expression: &str, _category: TypeCategory) -> String {
        format!("{expression} is null")
    }

    /// Whether `=` works for this type and tells apart all that is shown
    /// differently. If not, compare what is [`printed`](Self::printed).
    fn compares_exactly(&self, _type_name: &str) -> bool {
        false
    }

    /// Whether a unique key tells apart all that is shown differently. Under
    /// some collations `A` and `a` are the same key.
    fn has_exact_keys(&self) -> bool {
        true
    }

    /// Whether `returning` gives back what a statement has written.
    fn has_returning(&self) -> bool {
        true
    }

    /// The number that the last `insert` on this session made up for a row, or
    /// the number `given` if that was one. Only asked without `returning`.
    fn numbered(&self, given: Option<&str>) -> String {
        given.unwrap_or("null").to_owned()
    }

    /// What goes after the table to insert a row full of defaults.
    fn insert_defaults(&self) -> &'static str {
        "default values"
    }

    /// Goes after a `select` that has to see rows as they are now, not as they
    /// were when the transaction started.
    fn read_latest(&self) -> &'static str {
        ""
    }

    /// How many rows an `update` found, given how many the server says it
    /// changed, and what else it says.
    fn found_rows(&self, changed: u64, _tag: Option<&str>) -> u64 {
        changed
    }

    /// Whether the text matches a `LIKE` pattern, ignoring upper and lower
    /// case. The pattern escapes with a backslash.
    fn matches_pattern(&self, text: &str, pattern: &str) -> String {
        format!("lower({text}) like lower({})", self.quote_literal(pattern))
    }

    /// Whether the text matches a regular expression.
    fn matches_regex(&self, text: &str, regex: &str) -> String {
        format!("{text} regexp {}", self.quote_literal(regex))
    }

    /// Columns every table has that together find one row for as long as nobody
    /// changes it. Empty if there is nothing like that.
    fn row_address(&self) -> &'static [&'static str] {
        &[]
    }

    /// An expression with the start of a value longer than `limit` bytes, or
    /// the whole value, and one that tells whether it was cut. `None` for types
    /// that can't be long.
    fn shortened(
        &self,
        _column: &str,
        _type_name: &str,
        _category: TypeCategory,
        _limit: usize,
    ) -> Option<Shortened> {
        None
    }

    /// Run on a session that only shows tables. It should make the server
    /// prefer to deliver the first rows soon.
    fn prepare_browsing(&self) -> Option<&'static str> {
        None
    }

    /// Goes after the table to have its rows sorted by reading this index. `None`
    /// if the server does that by itself.
    fn sorted_by_index(&self, _index: &str) -> Option<String> {
        None
    }

    /// Run at the start of a transaction that saves changes. It should keep
    /// the server from waiting for other people's locks forever.
    fn prepare_saving(&self) -> Option<&'static str> {
        None
    }

    /// Undoes [`prepare_saving`](Self::prepare_saving) if that outlasts the
    /// transaction. Only then it is also run within a transaction of the user.
    fn finish_saving(&self) -> Option<&'static str> {
        None
    }

    /// A query for the settings that change how values are written as text.
    /// Text read under other settings must not be sent back.
    fn text_settings(&self) -> Option<&'static str> {
        None
    }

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

    /// How much one statement can break, judged by its text alone.
    fn risk(&self, statement: &str) -> Risk;

    /// Why a read-only session must not even send this statement, or `None` if
    /// it may. The server enforces read-only mode as well; this check catches
    /// what would switch that off, and gives a clearer answer.
    fn read_only_violation(&self, statement: &str) -> Option<String>;

    /// Writes the statements that create things, if that is supported.
    fn ddl(&self) -> Option<&'static dyn DdlWriter> {
        None
    }

    /// The same for a server that is known. Some speak the same language but
    /// differ in what they can change, and how.
    fn ddl_for(&self, _server: &ServerInfo) -> Option<&'static dyn DdlWriter> {
        self.ddl()
    }

    /// Reads and changes rows side by side with those of another database.
    fn rows(&self) -> Option<&'static dyn RowDialect> {
        None
    }

    /// Whether what one of these servers says about its objects can be run on
    /// the other.
    fn is_same_ddl(&self, _a: &ServerInfo, _b: &ServerInfo) -> bool {
        true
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

    /// The name of a role or user, as the catalog has it, for SQL.
    fn role(&self, name: &str) -> String {
        self.identifier(name)
    }

    /// Whether this keyword doesn't work as a name everywhere.
    fn needs_quotes(&self, word: &str) -> bool {
        self.keyword(word).is_some()
    }

    /// How the database keeps a name that is written without quotes.
    fn fold(&self, name: &str) -> String {
        name.to_lowercase()
    }

    /// Whether names that only differ in case are the same.
    fn ignores_case(&self) -> bool {
        false
    }

    /// The statement that takes rows for these columns of a table from
    /// [`Session::copy_in`](crate::Session::copy_in), written with
    /// [`bulk_row`](Dialect::bulk_row). `None` if inserting is all there is.
    /// The names must be quoted already.
    fn bulk_load(&self, _table: &str, _columns: &[String]) -> Option<String> {
        None
    }

    /// Whether that also works for values of this type.
    fn bulk_takes(&self, _type_name: &str) -> bool {
        true
    }

    /// Whether the server doesn't allow that at all, so that inserting is all
    /// there is.
    fn refuses_bulk(&self, _error: &QueryError) -> bool {
        false
    }

    /// Adds one row to what [`bulk_load`](Dialect::bulk_load) reads.
    fn bulk_row(&self, _row: &[Option<&str>], _out: &mut Vec<u8>) {}

    /// How rows get into a table that may have some of them already, or that
    /// takes no rows in bulk. `None` if this database can't.
    fn merge(&self, _merge: &Merge) -> Option<MergeSql> {
        None
    }

    /// What follows the values of an `INSERT` for rows that may be there
    /// already. `None` if this database needs a [`merge`](Dialect::merge). It
    /// finds rows by any unique key, whichever is asked for. The names must be
    /// quoted already.
    fn insert_ending(&self, _on_conflict: &OnConflict, _columns: &[String]) -> Option<String> {
        None
    }

    /// Starts a statement that adds rows and never changes others that are in
    /// their way.
    fn insert_into(&self) -> &'static str {
        "insert into"
    }

    /// The statement that makes a session refuse values that don't fit, and
    /// keep the others exactly as they are.
    fn prepare_loading(&self) -> Option<&'static str> {
        None
    }

    /// What a column of this type would lose of a value without a word, for
    /// databases that rather change values than refuse them. It goes on after
    /// the text of the value.
    fn loses(&self, _type_name: &str, _text: &str) -> Option<&'static str> {
        None
    }

    /// Whether [`insert_ending`](Dialect::insert_ending) only finds rows by the
    /// key it is given.
    fn finds_by_given_key(&self) -> bool {
        false
    }

    /// The statement for the start of a transaction that lets rows refer to
    /// others that only come later in it.
    fn defer_keys(&self) -> Option<&'static str> {
        None
    }

    /// The statement that empties a table and can be taken back.
    fn clear_table(&self, table: &str) -> String {
        format!("truncate table {table}")
    }

    /// The fastest statement that empties a table.
    fn truncate_table(&self, table: &str) -> String {
        format!("truncate table {table}")
    }

    /// Which row of a statement an error is about, counted from 1, and the
    /// message without it, if the server only says so in there.
    fn row_of(&self, _error: &QueryError) -> Option<(u64, String)> {
        None
    }

    /// Whether an error is about the rows of a statement, so that it could
    /// work without some of them.
    fn is_row_error(&self, error: &QueryError) -> bool {
        let code = error.code.as_deref().unwrap_or_default();
        code.starts_with("22") || code.starts_with("23")
    }

    /// Makes the sequence behind a column go on after the highest value in the
    /// table, once rows came with values of their own.
    fn continue_sequence(&self, _table: &ObjectName, _column: &str) -> Option<String> {
        None
    }

    /// The same for the columns of a key.
    fn key_type_for(&self, kind: ValueKind) -> &'static str {
        self.type_for(kind)
    }

    /// The usual type for new columns with such values.
    fn type_for(&self, kind: ValueKind) -> &'static str {
        match kind {
            ValueKind::Boolean => "boolean",
            ValueKind::Integer => "integer",
            ValueKind::BigInteger => "bigint",
            ValueKind::Decimal => "numeric",
            ValueKind::Float => "double precision",
            ValueKind::Date => "date",
            ValueKind::Time => "time",
            ValueKind::DateTime => "timestamp",
            ValueKind::DateTimeZone => "timestamp",
            ValueKind::Uuid => "varchar(36)",
            ValueKind::Json => "json",
            ValueKind::Text => "text",
        }
    }

    /// Starts a transaction, with more than one statement if need be.
    fn begin(&self, isolation: Isolation) -> String {
        match isolation {
            Isolation::Default => "begin".to_owned(),
            level => format!("begin isolation level {}", level.name()),
        }
    }

    /// Whether transactions can see more or less of each other.
    fn has_isolation(&self) -> bool {
        true
    }

    /// Starts a transaction that is going to change something.
    fn begin_writing(&self) -> &'static str {
        "begin"
    }

    /// Whether a query that is stopped leaves the transaction around it as it
    /// was.
    fn stopping_keeps_transaction(&self) -> bool {
        false
    }

    /// Whether a query certainly changes nothing, so that stopping it halfway
    /// loses nothing but rows. Any function it calls may write, so the answer
    /// is no unless all of them are known.
    fn only_reads(&self, statement: &str) -> bool {
        let _ = statement;
        false
    }

    /// Asks a session where it looks for names without a schema, one per row.
    /// `None` if there is no such thing.
    fn search_path_query(&self) -> Option<&'static str> {
        None
    }

    /// Asks any session where a new one would look for such names, one per row,
    /// without changing anything.
    fn default_search_path_query(&self) -> Option<&'static str> {
        None
    }

    /// Makes a session look for names in these schemas. `None` if that takes
    /// more than a statement.
    fn look_in(&self, _path: &[String]) -> Option<String> {
        None
    }

    /// Asks which schemas, tables, and functions with these names there are
    /// now. Each row has `schema`, `relation`, or `routine`, then the schema,
    /// the name, and for relations the columns with a comma between them.
    fn names_query(&self, _names: &[&str]) -> Option<String> {
        None
    }

    /// The statement that gives an object another name, which is quoted if
    /// needed. `None` if there is none for this kind.
    fn rename(&self, _object: &ObjectRef, _new: &str) -> Option<String> {
        None
    }

    /// Prepares a session of its own for [`examine`](crate::Session::examine),
    /// so that it never waits long. `None` if the database can't do that.
    fn examining_settings(&self) -> Option<&'static str> {
        None
    }

    /// Whether [`examine`](crate::Session::examine) costs nothing and leaves
    /// no trace, so that nobody has to be asked before every statement goes
    /// there. It then finds all mistakes, and [`check`] only gives advice.
    ///
    /// [`check`]: crate::sql::check::check
    fn examines_freely(&self) -> bool {
        false
    }

    /// Whether a certain mistake is one of the syntax, and not only something
    /// that doesn't fit the tables.
    fn is_syntax_mistake(&self, _error: &QueryError) -> bool {
        true
    }

    /// What to say about an error from examining a statement, if it is right in
    /// any session. Others depend on tables that only one of them knows.
    fn certain_mistake(&self, _error: &QueryError) -> Option<String> {
        None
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

    /// What [`check`](crate::sql::check::check) has to know, also about the
    /// server if there is one. `None` if it can't judge the SQL of this
    /// database.
    fn grammar(&self, _server: Option<&ServerInfo>) -> Option<&'static crate::sql::check::Grammar> {
        None
    }

    fn split(&self, sql: &str) -> Vec<Statement> {
        split(sql, self.lex_rules())
    }
}

/// Rows for a table that go through another one first. Names are quoted
/// already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merge<'a> {
    pub table: &'a str,
    pub columns: &'a [String],
    pub on_conflict: OnConflict<'a>,
    pub overrides_identity: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OnConflict<'a> {
    Fail,
    /// The row that is there stays.
    Skip,
    /// The row with the same values in these columns is changed.
    Update(&'a [String]),
}

/// See [`Dialect::merge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeSql {
    /// Creates the other table, which only this session sees.
    pub create: String,
    pub table: String,
    /// Its columns: those of the target, then one that numbers the rows. If a
    /// key comes twice, the last row counts.
    pub columns: Vec<String>,
    pub merge: String,
    pub clear: String,
}

/// What values look like, for choosing a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueKind {
    Boolean,
    Integer,
    BigInteger,
    Decimal,
    Float,
    Date,
    Time,
    DateTime,
    DateTimeZone,
    Uuid,
    Json,
    Text,
}

/// See [`Dialect::shortened`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortened {
    pub value: String,
    pub is_cut: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keyword {
    pub word: &'static str,
    /// Can't be used as a name without quotes.
    pub reserved: bool,
}

/// How much transactions see of each other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Isolation {
    /// Whatever the server is set up for.
    #[default]
    Default,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

impl Isolation {
    pub const ALL: [Self; 4] = [
        Self::Default,
        Self::ReadCommitted,
        Self::RepeatableRead,
        Self::Serializable,
    ];

    /// As it is written in SQL.
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::ReadCommitted => "read committed",
            Self::RepeatableRead => "repeatable read",
            Self::Serializable => "serializable",
        }
    }
}
