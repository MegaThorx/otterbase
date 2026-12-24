use super::{
    compare::SqliteRows,
    copy::{Copy, Direction},
    grammar::GRAMMAR,
    keywords::KEYWORDS,
    split,
    value::{Affinity, hex_digits, is_plain_integer, is_plain_number, is_plain_real, keeps_number},
    vocabulary::VOCABULARY,
};
use crate::{
    QueryError, Storage, TypeCategory,
    catalog::{ObjectKind, ObjectRef, RelationKind},
    compare::RowDialect,
    ddl::DdlWriter,
    dialect::{
        Destruction, Dialect, Isolation, Keyword, LexRules, OnConflict, Risk, Shortened, Statement,
        StatementClass, TokenKind, ValueKind, Vocabulary, tokens,
    },
    sql::check::Grammar,
};

pub struct SqliteDialect;

pub(super) const RULES: LexRules = LexRules {
    nested_comments: false,
    hash_comments: false,
    dollar_quotes: false,
    escape_strings: false,
    backslash_in_strings: false,
    double_quoted_strings: false,
    backtick_identifiers: true,
    bracket_identifiers: true,
    // Triggers are taken care of by the driver's own way of splitting.
    routine_bodies: false,
    mysql: false,
    sqlite: true,
};

/// Characters left of a value that is too long to show.
const SHOWN_WHEN_CUT: usize = 1000;

/// Pragmas that only read, also with an argument.
const READING: [&str; 15] = [
    "collation_list",
    "compile_options",
    "database_list",
    "foreign_key_check",
    "foreign_key_list",
    "function_list",
    "index_info",
    "index_list",
    "index_xinfo",
    "integrity_check",
    "module_list",
    "pragma_list",
    "quick_check",
    "table_info",
    "table_list",
];

/// Pragmas that do something without an argument.
const ACTING: [&str; 3] = ["incremental_vacuum", "optimize", "wal_checkpoint"];

/// Pragmas that change only the session they run on, and nothing about what
/// it may do.
const HARMLESS: [&str; 14] = [
    "analysis_limit",
    "automatic_index",
    "busy_timeout",
    "cache_size",
    "cache_spill",
    "case_sensitive_like",
    "cell_size_check",
    "hard_heap_limit",
    "mmap_size",
    "read_uncommitted",
    "reverse_unordered_selects",
    "soft_heap_limit",
    "temp_store",
    "threads",
];

/// Pragmas that change the session, and with an argument what it may do.
const SESSION: [&str; 11] = [
    "count_changes",
    "defer_foreign_keys",
    "empty_result_callbacks",
    "foreign_keys",
    "full_column_names",
    "ignore_check_constraints",
    "legacy_alter_table",
    "query_only",
    "recursive_triggers",
    "short_column_names",
    "trusted_schema",
];

#[derive(Clone, Copy, PartialEq)]
enum Pragma {
    Reads,
    Session {
        harmless: bool,
    },
    /// Changes the file.
    Writes,
}

impl Dialect for SqliteDialect {
    fn rows(&self) -> Option<&'static dyn RowDialect> {
        Some(&SqliteRows)
    }

    fn ddl(&self) -> Option<&'static dyn DdlWriter> {
        Some(&super::ddl::SqliteDdl)
    }

    fn lex_rules(&self) -> &'static LexRules {
        &RULES
    }

    fn keywords(&self) -> &'static [Keyword] {
        KEYWORDS
    }

    fn vocabulary(&self) -> &'static Vocabulary {
        &VOCABULARY
    }

    fn quote_identifier(&self, name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    /// SQLite stops reading at a zero character, wherever it stands.
    fn quote_literal(&self, text: &str) -> String {
        let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
        if !text.contains('\0') {
            return quote(text);
        }
        let parts: Vec<_> = text.split('\0').map(quote).collect();
        format!("({})", parts.join(" || char(0) || "))
    }

    /// For something the user typed. The column decides what becomes of it,
    /// and where it takes anything, a number is meant as one.
    fn literal(&self, type_name: &str, text: &str) -> String {
        let affinity = Affinity::of(type_name);
        let is_blob = self.type_category(type_name) == TypeCategory::Binary;
        match text {
            _ if is_blob && let Some(digits) = hex_digits(text) => format!("x'{digits}'"),
            _ if is_plain_integer(text) && !is_blob && affinity != Affinity::Text => text.into(),
            _ if is_plain_real(text) && !is_blob && affinity != Affinity::Text => text.into(),
            "true" | "false" if is_boolean(type_name) => text.into(),
            "Inf" if affinity.is_number() => "9e999".into(),
            "-Inf" if affinity.is_number() => "-9e999".into(),
            _ => self.quote_literal(text),
        }
    }

    fn stored_literal(&self, _type_name: &str, text: &str, storage: Storage) -> String {
        match (storage, text) {
            (Storage::Integer, text) if is_plain_integer(text) => text.into(),
            (Storage::Real, "Inf") => "9e999".into(),
            (Storage::Real, "-Inf") => "-9e999".into(),
            (Storage::Real, text) if is_plain_real(text) => text.into(),
            (Storage::Blob, text) if let Some(digits) = hex_digits(text) => format!("x'{digits}'"),
            (Storage::BrokenText, text) if let Some(digits) = hex_digits(text) => {
                format!("cast(x'{digits}' as text)")
            }
            _ => self.quote_literal(text),
        }
    }

    fn bytes_prefix(&self) -> &'static str {
        "0x"
    }

    fn has_dynamic_types(&self) -> bool {
        true
    }

    fn holds(&self, expression: &str, type_name: &str, text: &str, storage: Storage) -> String {
        let literal = self.stored_literal(type_name, text, storage);
        let kind = match storage {
            Storage::Integer => "integer",
            Storage::Real => "real",
            Storage::Text | Storage::BrokenText => {
                return format!(
                    "(typeof({expression}) = 'text' and {expression} = {literal} collate binary)"
                );
            }
            // Never equal to anything else.
            Storage::Blob => return format!("{expression} = {literal}"),
        };
        format!("(typeof({expression}) = '{kind}' and {expression} = {literal})")
    }

    fn printed(&self, expression: &str, type_name: &str) -> String {
        match Affinity::of(type_name) {
            Affinity::Integer | Affinity::Real => format!("cast({expression} as text)"),
            _ => format!(
                "case typeof({expression}) when 'blob' then '0x' || hex({expression}) \
                 else cast({expression} as text) end"
            ),
        }
    }

    /// Finds a number and a text that look the same, as nobody can tell them
    /// apart where this is asked for.
    fn prints(&self, expression: &str, _type_name: &str, text: &str) -> String {
        let quoted = self.quote_literal(text);
        match hex_digits(text) {
            Some(digits) => format!("{expression} in ({quoted}, x'{digits}')"),
            None if is_plain_number(text) => format!("{expression} in ({quoted}, {text})"),
            None => format!("{expression} = {quoted} collate binary"),
        }
    }

    /// Not with every collation.
    fn has_exact_keys(&self) -> bool {
        false
    }

    fn numbered(&self, given: Option<&str>) -> String {
        given.unwrap_or("last_insert_rowid()").to_owned()
    }

    fn has_default_keyword(&self) -> bool {
        false
    }

    /// `like` ignores case by itself, though only of the letters A to Z.
    fn matches_pattern(&self, text: &str, pattern: &str) -> String {
        format!("{text} like {} escape '\\'", self.quote_literal(pattern))
    }

    /// Only the app's own sessions have a function behind this.
    fn matches_regex(&self, text: &str, regex: &str) -> String {
        let regex = self.quote_literal(&format!("(?i){regex}"));
        format!("{text} regexp {regex}")
    }

    /// Tables can lack it, or call a column that. See
    /// [`TableDetails::address`](crate::data::TableDetails::address).
    fn row_address(&self) -> &'static [&'static str] {
        &["rowid"]
    }

    /// Any column can hold a long text, so only those that are surely numbers
    /// are left out.
    fn shortened(
        &self,
        column: &str,
        type_name: &str,
        _category: TypeCategory,
        limit: usize,
    ) -> Option<Shortened> {
        if matches!(Affinity::of(type_name), Affinity::Integer | Affinity::Real) {
            return None;
        }
        let is_cut = format!("coalesce(octet_length({column}) > {limit}, 0)");
        Some(Shortened {
            value: format!(
                "case when {is_cut} then substr({column}, 1, {SHOWN_WHEN_CUT}) else {column} end"
            ),
            is_cut,
        })
    }

    fn identifier(&self, name: &str) -> String {
        let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && !self.needs_quotes(name);
        match plain {
            true => name.to_owned(),
            false => self.quote_identifier(name),
        }
    }

    fn needs_quotes(&self, word: &str) -> bool {
        self.keyword(word).is_some_and(|keyword| keyword.reserved)
    }

    fn fold(&self, name: &str) -> String {
        name.to_owned()
    }

    fn ignores_case(&self) -> bool {
        true
    }

    /// By the words people use, as SQLite takes any name for a type.
    fn type_category(&self, type_name: &str) -> TypeCategory {
        use TypeCategory::*;
        let name = type_name.trim().to_ascii_lowercase();
        let base = name.split(['(', ' ']).next().unwrap_or_default();
        match base {
            "" | "any" => return Other,
            "json" | "jsonb" => return Json,
            "uuid" | "guid" | "uniqueidentifier" => return Uuid,
            "date" | "time" | "datetime" | "timestamp" | "datetime2" | "timestamptz" => {
                return DateTime;
            }
            // Kept as 0 and 1.
            "bool" | "boolean" | "bit" => return Number,
            "binary" | "varbinary" | "image" | "geometry" | "point" | "linestring" | "polygon"
            | "multipoint" | "multilinestring" | "multipolygon" | "geometrycollection" => {
                return Binary;
            }
            _ => {}
        }
        match Affinity::of(&name) {
            Affinity::Text => Text,
            Affinity::Integer | Affinity::Real => Number,
            Affinity::None => Binary,
            Affinity::Numeric => match base {
                "numeric" | "decimal" | "dec" | "number" | "money" | "currency" => Number,
                _ => Text,
            },
        }
    }

    /// The order in which SQLite looks for names.
    fn default_search_path_query(&self) -> Option<&'static str> {
        self.search_path_query()
    }

    fn examining_settings(&self) -> Option<&'static str> {
        Some("pragma query_only = on")
    }

    /// It is part of this program.
    fn examines_freely(&self) -> bool {
        true
    }

    /// Views, triggers, and keys that name it follow by themselves.
    fn rename(&self, object: &ObjectRef, new: &str) -> Option<String> {
        let name = self.qualified_name(&object.name.schema, &object.name.name);
        let new = self.identifier(new);
        match object.kind {
            ObjectKind::Relation(RelationKind::Table) => {
                Some(format!("alter table {name} rename to {new}"))
            }
            ObjectKind::Column => {
                let column = self.quote_identifier(object.detail.as_deref()?);
                Some(format!(
                    "alter table {name} rename column {column} to {new}"
                ))
            }
            _ => None,
        }
    }

    fn certain_mistake(&self, error: &QueryError) -> Option<String> {
        if error.code.as_deref() != Some("SQLITE_ERROR") {
            return None;
        }
        let mut chars = error.message.chars();
        let first = chars.next()?.to_uppercase();
        Some(first.chain(chars).collect())
    }

    fn is_syntax_mistake(&self, error: &QueryError) -> bool {
        let message = error.message.as_str();
        message.starts_with("near \"")
            || message.starts_with("unrecognized token")
            || message == "incomplete input"
    }

    fn grammar(&self, _server: Option<&crate::ServerInfo>) -> Option<&'static Grammar> {
        Some(&GRAMMAR)
    }

    fn search_path_query(&self) -> Option<&'static str> {
        Some(
            "select name from pragma_database_list \
             order by case name when 'temp' then 0 when 'main' then 1 else 2 end, seq",
        )
    }

    /// Columns can say that rows in the way are replaced.
    fn insert_into(&self) -> &'static str {
        "insert or abort into"
    }

    fn insert_ending(&self, on_conflict: &OnConflict, columns: &[String]) -> Option<String> {
        let key = match on_conflict {
            OnConflict::Fail => return Some(String::new()),
            OnConflict::Skip => return Some(" on conflict do nothing".into()),
            OnConflict::Update(key) => key,
        };
        let set: Vec<_> = columns
            .iter()
            .filter(|name| !key.contains(name))
            .map(|name| format!("{name} = excluded.{name}"))
            .collect();
        let key = key.join(", ");
        Some(match set.is_empty() {
            true => format!(" on conflict ({key}) do nothing"),
            false => format!(" on conflict ({key}) do update set {}", set.join(", ")),
        })
    }

    fn clear_table(&self, table: &str) -> String {
        format!("delete from {table}")
    }

    fn truncate_table(&self, table: &str) -> String {
        self.clear_table(table)
    }

    fn loses(&self, type_name: &str, text: &str) -> Option<&'static str> {
        let is_lost = Affinity::of(type_name).is_number() && !keeps_number(text);
        is_lost.then_some("has more digits than SQLite keeps in a column for numbers")
    }

    fn finds_by_given_key(&self) -> bool {
        true
    }

    fn defer_keys(&self) -> Option<&'static str> {
        Some("pragma defer_foreign_keys = on")
    }

    fn is_row_error(&self, error: &QueryError) -> bool {
        let code = error.code.as_deref().unwrap_or_default();
        code.starts_with("SQLITE_CONSTRAINT") || code == "SQLITE_MISMATCH"
    }

    fn type_for(&self, kind: ValueKind) -> &'static str {
        match kind {
            ValueKind::Boolean => "boolean",
            ValueKind::Integer | ValueKind::BigInteger => "integer",
            ValueKind::Decimal => "numeric",
            ValueKind::Float => "real",
            ValueKind::Date => "date",
            // Neither can be taken for a number, but as text it surely isn't.
            ValueKind::Time | ValueKind::Uuid | ValueKind::Json | ValueKind::Text => "text",
            ValueKind::DateTime | ValueKind::DateTimeZone => "datetime",
        }
    }

    /// There is only one level, and it is the strictest.
    fn begin(&self, _: Isolation) -> String {
        "begin".to_owned()
    }

    fn has_isolation(&self) -> bool {
        false
    }

    /// Two transactions that read first and write later would block each
    /// other, and neither could go on.
    fn begin_writing(&self) -> &'static str {
        "begin immediate"
    }

    fn stopping_keeps_transaction(&self) -> bool {
        true
    }

    /// No function that SQLite has changes anything.
    fn only_reads(&self, statement: &str) -> bool {
        let words = Words::of(statement);
        words.at(0) != "pragma" && self.classify(statement) == StatementClass::Query
    }

    fn split(&self, sql: &str) -> Vec<Statement> {
        split::split(sql)
    }

    fn classify(&self, statement: &str) -> StatementClass {
        match Copy::read(statement).map(|copy| copy.direction) {
            Some(Direction::Backup) => return StatementClass::Query,
            Some(Direction::Restore) => return StatementClass::Definition,
            None => {}
        }
        let words = Words::of(statement);
        match words.at(0) {
            // It never runs what it explains.
            "select" | "values" | "explain" => StatementClass::Query,
            "with" if words.change.is_some() => StatementClass::Write,
            "with" => StatementClass::Query,
            "insert" | "update" | "delete" | "replace" => StatementClass::Write,
            "create" | "alter" | "drop" => StatementClass::Definition,
            "begin" | "commit" | "end" | "rollback" | "savepoint" | "release" => {
                StatementClass::Transaction
            }
            "attach" | "detach" => StatementClass::Session,
            "pragma" => match words.pragma() {
                Pragma::Reads => StatementClass::Query,
                Pragma::Session { .. } => StatementClass::Session,
                Pragma::Writes => StatementClass::Other,
            },
            _ => StatementClass::Other,
        }
    }

    fn risk(&self, statement: &str) -> Risk {
        match Copy::read(statement).map(|copy| copy.direction) {
            Some(Direction::Backup) => return Risk::Reads,
            Some(Direction::Restore) => return Risk::Destroys(Destruction::Replace),
            None => {}
        }
        let words = Words::of(statement);
        let destroys = match words.at(0) {
            "drop" => Some(Destruction::Drop),
            "alter" if words.drops_column() => Some(Destruction::Drop),
            "explain" => None,
            _ => words.changes_every_row(),
        };
        if let Some(destruction) = destroys {
            return Risk::Destroys(destruction);
        }
        match self.classify(statement) {
            StatementClass::Write | StatementClass::Definition | StatementClass::Other => {
                Risk::Writes
            }
            StatementClass::Query | StatementClass::Transaction | StatementClass::Session => {
                Risk::Reads
            }
        }
    }

    fn read_only_violation(&self, statement: &str) -> Option<String> {
        if let Some(copy) = Copy::read(statement)
            && copy.direction == Direction::Backup
        {
            return None;
        }
        let words = Words::of(statement);
        let refuse = |what: &str| Some(format!("This connection is read-only: {what}"));
        let first = words.at(0);
        match first {
            "" | "select" | "values" | "explain" | "begin" | "commit" | "end" | "rollback"
            | "savepoint" | "release" | "attach" | "detach" => None,
            "with" if words.change.is_none() => None,
            "with" => refuse("this statement can change data."),
            "pragma" => match words.pragma() {
                Pragma::Reads | Pragma::Session { harmless: true } => None,
                Pragma::Session { harmless: false } => {
                    refuse("statements that could switch that off aren't allowed.")
                }
                Pragma::Writes => refuse("this pragma can change the database."),
            },
            "vacuum" if words.has("into") => refuse("writing a file isn't allowed."),
            _ => refuse(&format!("{} isn't allowed.", first.to_uppercase())),
        }
    }
}

fn is_boolean(type_name: &str) -> bool {
    let name = type_name.trim();
    name.eq_ignore_ascii_case("bool") || name.eq_ignore_ascii_case("boolean")
}

/// The name behind any of the three kinds of quotes.
pub(super) fn unquoted(text: &str) -> String {
    let mut chars = text.chars();
    let quote = match chars.next() {
        Some('[') => {
            let inner = chars.as_str();
            return inner.strip_suffix(']').unwrap_or(inner).to_owned();
        }
        Some(quote @ ('"' | '`' | '\'')) => quote,
        _ => return text.to_owned(),
    };
    let inner = chars.as_str();
    let inner = inner.strip_suffix(quote).unwrap_or(inner);
    inner.replace(&format!("{quote}{quote}"), &quote.to_string())
}

/// The words of a statement, lower case, with everything else as `""`, except
/// for the symbols that tell pragmas apart.
struct Words {
    words: Vec<String>,
    /// How many parentheses are open around each word.
    depths: Vec<usize>,
    /// The word in no parentheses that changes rows.
    change: Option<usize>,
}

impl Words {
    fn of(statement: &str) -> Self {
        let mut words = Vec::new();
        let mut depths = Vec::new();
        let mut change = None;
        let mut depth = 0usize;
        for token in tokens(statement, &RULES) {
            let text = &statement[token.range];
            let word = match token.kind {
                TokenKind::Comment => continue,
                TokenKind::Word => {
                    let word = text.to_ascii_lowercase();
                    let changes =
                        matches!(word.as_str(), "insert" | "update" | "delete" | "replace");
                    // Behind `with`, the first of these at the top is what the
                    // statement does, unless it is the name of a table there.
                    let is_name = matches!(words.last().map(String::as_str), Some("with" | ","));
                    let calls = statement_calls(&word, statement, text);
                    if changes && depth == 0 && !is_name && !calls {
                        change.get_or_insert(words.len());
                    }
                    word
                }
                // A pragma can be written in quotes, and so can its value.
                TokenKind::QuotedIdentifier if words.first().is_some_and(|w| w == "pragma") => {
                    unquoted(text).to_ascii_lowercase()
                }
                TokenKind::Symbol => {
                    match text {
                        "(" => depth += 1,
                        ")" => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    match text {
                        "(" | "=" | "." | "," => text.to_owned(),
                        _ => String::new(),
                    }
                }
                _ => String::new(),
            };
            words.push(word);
            depths.push(depth);
        }
        Self {
            words,
            depths,
            change,
        }
    }

    fn at(&self, ix: usize) -> &str {
        self.words.get(ix).map_or("", String::as_str)
    }

    fn has(&self, word: &str) -> bool {
        self.words.iter().any(|other| other == word)
    }

    /// What `pragma schema.name = value` or `pragma name(value)` does.
    fn pragma(&self) -> Pragma {
        let name = if self.at(2) == "." { 3 } else { 1 };
        let has_value = matches!(self.at(name + 1), "=" | "(");
        let name = self.at(name);
        if READING.contains(&name) || name == "table_xinfo" || name == "data_version" {
            return Pragma::Reads;
        }
        if ACTING.contains(&name) {
            return Pragma::Writes;
        }
        if !has_value {
            // `shrink_memory` only frees some.
            return Pragma::Reads;
        }
        if HARMLESS.contains(&name) {
            return Pragma::Session { harmless: true };
        }
        match SESSION.contains(&name) {
            true => Pragma::Session { harmless: false },
            false => Pragma::Writes,
        }
    }

    /// Looks for an update or delete that nothing holds back.
    fn changes_every_row(&self) -> Option<Destruction> {
        let start = self.change.filter(|_| {
            matches!(
                self.at(0),
                "with" | "insert" | "update" | "delete" | "replace"
            )
        })?;
        let destruction = match self.at(start) {
            "update" => Destruction::UpdateAll,
            "delete" => Destruction::DeleteAll,
            _ => return None,
        };
        let is_limited =
            (start..self.words.len()).any(|ix| self.depths[ix] == 0 && self.at(ix) == "where");
        (!is_limited).then_some(destruction)
    }

    /// Whether `alter table` drops something that holds data.
    fn drops_column(&self) -> bool {
        self.words
            .iter()
            .position(|word| word == "drop")
            .is_some_and(|ix| !matches!(self.at(ix + 1), "constraint" | "not"))
    }
}

/// Whether `replace` is the function here and not the statement.
fn statement_calls(word: &str, statement: &str, text: &str) -> bool {
    let end = text.as_ptr() as usize - statement.as_ptr() as usize + text.len();
    word == "replace" && statement[end..].trim_start().starts_with('(')
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALECT: SqliteDialect = SqliteDialect;

    #[test]
    fn keywords_are_those_of_this_sqlite() {
        assert!(KEYWORDS.is_sorted_by(|a, b| a.word < b.word));
        // SAFETY: only counts.
        let count = unsafe { rusqlite::ffi::sqlite3_keyword_count() };
        assert_eq!(KEYWORDS.len(), count as usize);
        assert!(DIALECT.keyword("Select").unwrap().reserved);
    }

    #[test]
    fn quoting() {
        assert_eq!(DIALECT.quote_identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(DIALECT.quote_literal("it's"), "'it''s'");
        assert_eq!(DIALECT.quote_literal("a\0b"), "('a' || char(0) || 'b')");
        for name in ["orders_2", "Orders", "key"] {
            assert_eq!(DIALECT.identifier(name), name);
        }
        for name in ["select", "2a", "", "a b", "é", "index"] {
            assert_eq!(DIALECT.identifier(name), format!("\"{name}\""));
        }
        for (text, name) in [
            ("[a]", "a"),
            ("`a``b`", "a`b"),
            ("\"a\"\"\"", "a\""),
            ("a", "a"),
        ] {
            assert_eq!(unquoted(text), name);
        }
    }

    #[test]
    fn values_keep_what_they_are() {
        for (storage, text, literal) in [
            (Storage::Integer, "1", "1"),
            (Storage::Text, "1", "'1'"),
            (Storage::Real, "1.0", "1.0"),
            (Storage::Real, "-Inf", "-9e999"),
            (Storage::Blob, "0x31", "x'31'"),
            (Storage::Text, "0x31", "'0x31'"),
            (Storage::BrokenText, "0xFF", "cast(x'FF' as text)"),
        ] {
            assert_eq!(DIALECT.stored_literal("", text, storage), literal);
        }
        for (type_name, text, literal) in [
            ("integer", "12", "12"),
            ("integer", "abc", "'abc'"),
            ("text", "12", "'12'"),
            ("", "12", "12"),
            ("", "012", "'012'"),
            ("blob", "0xff", "x'ff'"),
            ("blob", "12", "'12'"),
            ("boolean", "true", "true"),
            ("text", "0xff", "'0xff'"),
        ] {
            assert_eq!(DIALECT.literal(type_name, text), literal);
        }
    }

    #[test]
    fn classifies() {
        use StatementClass::*;
        for (sql, class) in [
            ("select 1", Query),
            ("with a as (delete from b) select 1", Query),
            ("with a as (select 1) delete from b", Write),
            ("with a as (select 1) select replace(b, 1, 2) from a", Query),
            ("with a as (select 1) replace into b select * from a", Write),
            ("explain delete from b", Query),
            ("explain query plan select 1", Query),
            ("Replace into b values (1)", Write),
            ("create table a (b)", Definition),
            ("end", Transaction),
            ("pragma table_info(a)", Query),
            ("pragma main.user_version", Query),
            ("pragma main.user_version = 1", Other),
            ("pragma foreign_keys = off", Session),
            ("pragma \"foreign_keys\"(0)", Session),
            ("vacuum", Other),
            ("attach 'a' as b", Session),
        ] {
            assert_eq!(DIALECT.classify(sql), class, "{sql}");
        }
    }

    #[test]
    fn tells_how_much_a_statement_can_break() {
        use Destruction::*;
        let all = Risk::Destroys;
        for (sql, risk) in [
            ("select 1", Risk::Reads),
            ("explain drop table a", Risk::Reads),
            ("delete from a", all(DeleteAll)),
            ("delete from a where b", Risk::Writes),
            ("delete from a returning (select 1 where 1)", all(DeleteAll)),
            ("update a set b = 1", all(UpdateAll)),
            ("update or ignore a set b = 1 where c", Risk::Writes),
            (
                "with c as (select 1 where 1) update a set b = 1",
                all(UpdateAll),
            ),
            (
                "insert into a values (1) on conflict do update set b = 1",
                Risk::Writes,
            ),
            ("drop index a", all(Drop)),
            ("alter table a drop column b", all(Drop)),
            ("alter table a drop b", all(Drop)),
            ("alter table a rename to b", Risk::Writes),
            ("vacuum", Risk::Writes),
            ("pragma journal_mode = wal", Risk::Writes),
            ("pragma wal_checkpoint", Risk::Writes),
            ("pragma cache_size = 1", Risk::Reads),
            ("begin", Risk::Reads),
        ] {
            assert_eq!(DIALECT.risk(sql), risk, "{sql}");
        }
    }

    #[test]
    fn read_only_sessions_refuse_to_be_opened_up() {
        for sql in [
            "select 1",
            "with a as (select 1) select * from a",
            "pragma table_info(a)",
            "pragma journal_mode",
            "pragma cache_size = 100",
            "explain delete from a",
            "attach 'a' as b",
            "-- nothing",
        ] {
            assert_eq!(DIALECT.read_only_violation(sql), None, "{sql}");
        }
        for sql in [
            "pragma query_only = off",
            "pragma [query_only](0)",
            "/* a */ pragma main.query_only = 0",
            "pragma writable_schema = 1",
            "pragma optimize",
            "delete from a",
            "with a as (select 1) delete from b",
            "vacuum into 'a'",
            "create temp table a (b)",
            "reindex",
        ] {
            assert!(DIALECT.read_only_violation(sql).is_some(), "{sql}");
        }
    }
}
