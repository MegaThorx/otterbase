use std::collections::BTreeSet;

use super::{keywords::KEYWORDS, split, vocabulary::VOCABULARY};
use crate::{
    TypeCategory,
    dialect::{
        Destruction, Dialect, Isolation, Keyword, LexRules, Risk, Statement, StatementClass, Token,
        TokenKind, Vocabulary, tokens,
    },
};

pub struct MySqlDialect;

/// The driver makes sure that `ANSI_QUOTES` and `NO_BACKSLASH_ESCAPES` are off.
pub(super) const RULES: LexRules = LexRules {
    nested_comments: false,
    hash_comments: true,
    dollar_quotes: false,
    escape_strings: false,
    backslash_in_strings: true,
    double_quoted_strings: true,
    backtick_identifiers: true,
    bracket_identifiers: false,
    routine_bodies: true,
    mysql: true,
};

impl MySqlDialect {
    /// The word a statement starts with, lower case.
    pub(super) fn first_word(statement: &str) -> String {
        Words::of(statement).at(0).to_owned()
    }

    /// Whether a statement can't even call a function.
    pub(super) fn only_shows(statement: &str) -> bool {
        matches!(
            Self::first_word(statement).as_str(),
            "show" | "help" | "use" | "commit" | "rollback" | "savepoint" | "release"
        )
    }
}

impl Dialect for MySqlDialect {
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
        format!("`{}`", name.replace('`', "``"))
    }

    fn quote_literal(&self, text: &str) -> String {
        format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
    }

    fn identifier(&self, name: &str) -> String {
        let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && !self.keyword(name).is_some_and(|keyword| keyword.reserved);
        match plain {
            true => name.to_owned(),
            false => self.quote_identifier(name),
        }
    }

    /// Names keep their case. See [`Dialect::ignores_case`].
    fn fold(&self, name: &str) -> String {
        name.to_owned()
    }

    /// True for columns and routines on every server, and for tables on most
    /// desktops. Where it isn't, two tables that only differ in case are rare.
    fn ignores_case(&self) -> bool {
        true
    }

    fn type_category(&self, type_name: &str) -> TypeCategory {
        use TypeCategory::*;
        let type_name = type_name.to_ascii_lowercase();
        let base = type_name.split(['(', ' ']).next().unwrap_or_default();
        match base {
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal"
            | "numeric" | "float" | "double" | "real" | "year" => Number,
            "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "set" => Text,
            "bool" | "boolean" => Boolean,
            "date" | "time" | "datetime" | "timestamp" => DateTime,
            "json" => Json,
            "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "bit" => {
                Binary
            }
            "uuid" => Uuid,
            "enum" => Enum,
            "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
            | "multipolygon" | "geometrycollection" | "geomcollection" => Geometry,
            "inet4" | "inet6" => Network,
            _ => Other,
        }
    }

    fn search_path_query(&self) -> Option<&'static str> {
        Some("select database() from dual where database() is not null")
    }

    fn begin(&self, isolation: Isolation) -> String {
        match isolation {
            Isolation::Default => "start transaction".to_owned(),
            level => format!(
                "set transaction isolation level {}; start transaction",
                level.name()
            ),
        }
    }

    fn split(&self, sql: &str) -> Vec<Statement> {
        split::split(sql)
    }

    fn classify(&self, statement: &str) -> StatementClass {
        let words = Words::of(statement);
        match words.at(0) {
            "select" | "table" | "values" | "with" if words.writes_file() => StatementClass::Other,
            "select" | "table" | "values" | "show" | "describe" | "desc" | "help" => {
                StatementClass::Query
            }
            "with" if words.changes_rows() => StatementClass::Write,
            "with" => StatementClass::Query,
            "explain" | "analyze" if words.changes_rows() && words.has("analyze") => {
                StatementClass::Write
            }
            "explain" => StatementClass::Query,
            "analyze" if words.analyzes_query() => StatementClass::Query,
            "insert" | "update" | "delete" | "replace" | "load" | "import" => StatementClass::Write,
            "create" | "alter" | "drop" | "truncate" | "rename" | "grant" | "revoke" => {
                StatementClass::Definition
            }
            // Also `set transaction`, which must come before a transaction.
            "start" if words.at(1) != "transaction" => StatementClass::Other,
            "begin" if words.at(1) == "not" => StatementClass::Other,
            "begin" | "start" | "commit" | "rollback" | "savepoint" | "release" | "xa" => {
                StatementClass::Transaction
            }
            "set" if words.at(1) == "transaction" || words.at(2) == "transaction" => {
                StatementClass::Transaction
            }
            "set" | "use" | "prepare" | "deallocate" | "lock" | "unlock" => StatementClass::Session,
            _ => StatementClass::Other,
        }
    }

    fn risk(&self, statement: &str) -> Risk {
        let words = Words::of(statement);
        let explains = matches!(words.at(0), "explain" | "describe" | "desc");
        let runs = !explains || words.has("analyze");
        let destroys = match words.at(0) {
            "truncate" => Some(Destruction::Truncate),
            "drop" => Some(Destruction::Drop),
            "alter" if words.has_sequence(&["truncate", "partition"]) => {
                Some(Destruction::Truncate)
            }
            "alter" if words.drops_part() => Some(Destruction::Drop),
            // The old table is gone, with its rows.
            "create" if words.has_sequence(&["or", "replace", "table"]) => Some(Destruction::Drop),
            _ if runs => words.changes_every_row(),
            _ => None,
        };
        if let Some(destruction) = destroys {
            return Risk::Destroys(destruction);
        }
        let writes = match self.classify(statement) {
            StatementClass::Write | StatementClass::Definition | StatementClass::Other => true,
            StatementClass::Query => false,
            StatementClass::Transaction => words.at(0) == "xa",
            // For everyone, not only for this session.
            StatementClass::Session => {
                words.at(0) == "set"
                    && words.has_any(&["global", "persist", "persist_only", "password"])
            }
        };
        match writes {
            true => Risk::Writes,
            false => Risk::Reads,
        }
    }

    fn only_reads(&self, statement: &str) -> bool {
        let words = Words::of(statement);
        if self.classify(statement) != StatementClass::Query || words.at(0) == "analyze" {
            return false;
        }
        // Assignments outlast the statement, and sequences count.
        if words.runs_comments
            || words.has("into")
            || words.has_sequence(&["next", "value"])
            || words.assigns
        {
            return false;
        }
        let tokens: Vec<Token> = tokens(statement, &RULES)
            .filter(|token| token.kind != TokenKind::Comment)
            .collect();
        let text = |ix: usize| &statement[tokens[ix].range.clone()];
        (1..tokens.len()).filter(|&ix| text(ix) == "(").all(|ix| {
            let before = |n: usize| ix.checked_sub(n).map_or("", text);
            // What follows `as` is a type or the name of a table.
            if before(2).eq_ignore_ascii_case("as") {
                return true;
            }
            match tokens[ix - 1].kind {
                TokenKind::Word => {
                    let name = before(1).to_ascii_lowercase();
                    let is_function = FUNCTIONS.contains(&name.as_str());
                    // `count (a)` with a space can call a stored function.
                    let is_joined = tokens[ix - 1].range.end == tokens[ix].range.start;
                    before(2) != "."
                        && (WORDS_BEFORE_PARENTHESIS.contains(&name.as_str())
                            || (is_function && is_joined))
                }
                TokenKind::QuotedIdentifier => false,
                _ => true,
            }
        })
    }

    fn read_only_violation(&self, statement: &str) -> Option<String> {
        let words = Words::of(statement);
        let refuse = |what: &str| Some(format!("This connection is read-only: {what}"));
        let first = words.at(0);
        if words.runs_comments {
            return refuse("comments that the server runs aren't allowed.");
        }
        // Everything that isn't known to only read is refused.
        let reads = match first {
            "" | "select" | "table" | "values" | "show" | "with" | "explain" | "describe"
            | "desc" | "help" | "use" | "commit" | "rollback" | "savepoint" | "release" | "set" => {
                true
            }
            "analyze" => words.analyzes_query(),
            // MariaDB runs whole programs with `begin not atomic`.
            "begin" => matches!(words.at(1), "" | "work"),
            "start" => words.at(1) == "transaction",
            _ => false,
        };
        if words.writes_file() {
            return refuse("writing a file isn't allowed.");
        }
        if !reads || words.changes_rows() {
            return match first {
                "with" | "explain" | "analyze" | "begin" | "start" => {
                    refuse("this statement can change data.")
                }
                _ => refuse(&format!("{} isn't allowed.", first.to_uppercase())),
            };
        }
        // Some change the mode itself, others how the server reads SQL, which
        // this check relies on.
        let switches_mode = words.has_sequence(&["read", "write"])
            || (first == "set"
                && (words.has_any(&[
                    "transaction_read_only",
                    "tx_read_only",
                    "global",
                    "persist",
                    "persist_only",
                    "password",
                    "statement",
                    "sql_mode",
                    "names",
                    "character",
                    "charset",
                    "character_set_client",
                ]) || words.has_sequence(&["default", "role"])));
        if switches_mode {
            return refuse("statements that could switch that off aren't allowed.");
        }
        None
    }
}

/// Keywords and types that a parenthesis can follow. Not `lateral`, which can
/// be the name of a function on MariaDB.
#[rustfmt::skip]
const WORDS_BEFORE_PARENTHESIS: &[&str] = &[
    "all", "and", "any", "as", "between", "binary", "by", "case", "char", "decimal", "distinct",
    "div", "else", "except", "exists", "from", "having", "in", "index", "intersect", "is", "join",
    "key", "like", "limit", "mod", "not", "offset", "on", "or", "over", "partition",
    "regexp", "rlike", "select", "some", "straight_join", "then", "union", "using", "values", "when",
    "where", "xor",
];

/// Built-in functions of both MySQL and MariaDB that change nothing. What is
/// missing here only makes the rest of a long result slower to skip.
#[rustfmt::skip]
const FUNCTIONS: &[&str] = &[
    // Aggregates and window functions
    "avg", "bit_and", "bit_or", "bit_xor", "count", "cume_dist", "dense_rank", "first_value",
    "group_concat", "json_arrayagg", "json_objectagg", "lag", "last_value", "lead", "max", "min",
    "nth_value", "ntile", "percent_rank", "rank", "row_number", "std", "stddev", "stddev_pop",
    "stddev_samp", "sum", "var_pop", "var_samp", "variance",
    // Values
    "abs", "adddate", "ascii", "bin", "cast", "ceil", "ceiling", "char_length", "coalesce", "concat",
    "concat_ws", "conv", "convert", "convert_tz", "crc32", "curdate", "current_date",
    "current_timestamp", "curtime", "database", "date", "date_add", "date_format", "date_sub",
    "datediff", "day", "dayname", "dayofmonth", "dayofweek", "dayofyear", "elt", "exp", "extract",
    "field", "find_in_set", "floor", "format", "from_days", "from_unixtime", "greatest", "hex",
    "hour", "if", "ifnull", "inet6_aton", "inet6_ntoa", "inet_aton", "inet_ntoa", "instr", "interval",
    "isnull", "json_array", "json_contains", "json_extract", "json_keys", "json_length",
    "json_object", "json_quote", "json_search", "json_type", "json_unquote", "json_valid",
    "json_value", "last_day", "lcase", "least", "left", "length", "ln", "locate", "log", "log10",
    "log2", "lower", "lpad", "ltrim", "md5", "microsecond", "minute", "month", "monthname", "now",
    "nullif", "octet_length", "ord", "position", "pow", "power", "quarter", "rand",
    "regexp_replace", "regexp_substr", "repeat", "replace", "reverse", "right", "round", "rpad",
    "rtrim", "second", "sec_to_time", "sha1", "sha2", "sign", "space", "sqrt", "str_to_date",
    "strcmp", "subdate", "substr", "substring", "substring_index", "sysdate", "time",
    "time_format", "time_to_sec", "timediff", "timestamp", "timestampadd", "timestampdiff",
    "to_base64", "to_days", "trim", "truncate", "ucase", "unhex", "unix_timestamp", "upper",
    "utc_timestamp", "week", "weekday", "year", "yearweek",
];

/// Every name in a statement, whatever it stands for.
pub(super) fn names(statement: &str) -> BTreeSet<String> {
    tokens(statement, &RULES)
        .filter_map(|token| {
            let text = &statement[token.range];
            match token.kind {
                TokenKind::Word => {
                    let keyword = MySqlDialect.keyword(text);
                    (!keyword.is_some_and(|keyword| keyword.reserved)).then(|| text.to_owned())
                }
                TokenKind::QuotedIdentifier => Some(unquoted(text)),
                _ => None,
            }
        })
        .collect()
}

/// The name behind backticks.
fn unquoted(text: &str) -> String {
    let inner = text.strip_prefix('`').unwrap_or(text);
    let inner = inner.strip_suffix('`').unwrap_or(inner);
    inner.replace("``", "`")
}

/// The words of a statement, lower case, with everything else as `""`.
/// Quoted names are included without their quotes.
struct Words {
    words: Vec<String>,
    /// How many parentheses are open around each word.
    depths: Vec<usize>,
    /// The word in no parentheses that changes rows.
    change: Option<usize>,
    /// Holds a `/*! … */`.
    runs_comments: bool,
    /// Sets a variable on the way, with `:=`.
    assigns: bool,
}

/// Words that mean something else when they are quoted.
const NEVER_NAMES: [&str; 5] = ["where", "limit", "drop", "update", "delete"];

impl Words {
    fn of(statement: &str) -> Self {
        let mut words: Vec<String> = Vec::new();
        let mut depths = Vec::new();
        let mut change = None;
        let (mut runs_comments, mut assigns) = (false, false);
        let mut depth = 0usize;
        let mut colon_ends = None;
        for token in tokens(statement, &RULES) {
            let text = &statement[token.range.clone()];
            match token.kind {
                TokenKind::Comment => {}
                TokenKind::Word => {
                    let word = text.to_ascii_lowercase();
                    let changes_rows =
                        matches!(word.as_str(), "insert" | "update" | "delete" | "replace");
                    // `for update` only locks rows.
                    let locks = words.last().is_some_and(|last| last == "for");
                    if changes_rows && depth == 0 && !locks {
                        change.get_or_insert(words.len());
                    }
                    words.push(word);
                }
                TokenKind::QuotedIdentifier => {
                    let name = unquoted(text).to_ascii_lowercase();
                    words.push(match NEVER_NAMES.contains(&name.as_str()) {
                        true => String::new(),
                        false => name,
                    });
                }
                TokenKind::Symbol => {
                    runs_comments |= text.starts_with("/*");
                    assigns |= text == "=" && colon_ends == Some(token.range.start);
                    colon_ends = (text == ":").then_some(token.range.end);
                    match text {
                        // `(select 1)` and `((select 1))` are queries.
                        "(" if words.is_empty() => continue,
                        "(" => depth += 1,
                        ")" => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    words.push(String::new());
                }
                _ => words.push(String::new()),
            }
            depths.resize(words.len(), depth);
        }
        Self {
            words,
            depths,
            change,
            runs_comments,
            assigns,
        }
    }

    fn at(&self, ix: usize) -> &str {
        self.words.get(ix).map_or("", String::as_str)
    }

    fn has(&self, word: &str) -> bool {
        self.words.iter().any(|other| other == word)
    }

    fn has_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.has(word))
    }

    fn has_sequence(&self, sequence: &[&str]) -> bool {
        self.words
            .windows(sequence.len())
            .any(|window| window == sequence)
    }

    fn writes_file(&self) -> bool {
        self.has_sequence(&["into", "outfile"]) || self.has_sequence(&["into", "dumpfile"])
    }

    /// `analyze select`, which MariaDB has instead of `explain analyze`, and
    /// not `analyze table`.
    fn analyzes_query(&self) -> bool {
        matches!(self.at(1), "select" | "format" | "with")
    }

    /// Whether the statement inserts, updates, or deletes, directly or behind
    /// `with` or `explain`.
    fn changes_rows(&self) -> bool {
        match self.at(0) {
            "insert" | "update" | "delete" | "replace" => true,
            "with" | "explain" | "analyze" | "describe" | "desc" => self.change.is_some(),
            _ => false,
        }
    }

    /// Looks for an update or delete that nothing holds back.
    fn changes_every_row(&self) -> Option<Destruction> {
        let start = self.change.filter(|_| self.changes_rows())?;
        let destruction = match self.at(start) {
            "update" => Destruction::UpdateAll,
            "delete" => Destruction::DeleteAll,
            _ => return None,
        };
        let is_limited = (start..self.words.len())
            .any(|ix| self.depths[ix] == 0 && matches!(self.at(ix), "where" | "limit"));
        (!is_limited).then_some(destruction)
    }

    /// Whether `ALTER` drops something that holds data, such as a column. A
    /// default or a key can be added again.
    fn drops_part(&self) -> bool {
        self.words.iter().enumerate().any(|(ix, word)| {
            word == "drop"
                && !matches!(
                    self.at(ix + 1),
                    "default" | "index" | "key" | "primary" | "foreign" | "constraint" | "check"
                )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALECT: MySqlDialect = MySqlDialect;

    #[test]
    fn keywords_are_sorted() {
        assert!(KEYWORDS.is_sorted_by(|a, b| a.word < b.word));
        assert!(DIALECT.keyword("SELECT").unwrap().reserved);
        assert!(DIALECT.keyword("otter").is_none());
    }

    #[test]
    fn quoting() {
        assert_eq!(DIALECT.quote_identifier("a`b"), "`a``b`");
        assert_eq!(DIALECT.quote_literal("it's"), "'it''s'");
        assert_eq!(DIALECT.quote_literal(r"\'"), r"'\\'''");
        for name in ["orders_2", "Orders", "comment"] {
            assert_eq!(DIALECT.identifier(name), name);
        }
        for name in ["select", "rank", "2a", "", "a b", "é", "a$"] {
            assert_eq!(DIALECT.identifier(name), format!("`{name}`"));
        }
    }

    #[test]
    fn classifies() {
        use StatementClass::*;
        for (sql, class) in [
            ("select 1", Query),
            ("/* a */ ((select 1))", Query),
            ("select a from b for update", Query),
            ("select 1 into outfile '/tmp/a'", Other),
            ("with a as (select 1) select * from a", Query),
            ("with a as (select 1) delete from b", Write),
            ("with a as (select replace(b, 1, 2)) select * from a", Query),
            ("explain update b set c = 1", Query),
            ("explain analyze delete from b", Write),
            ("analyze update b set c = 1", Write),
            ("analyze format=json select 1", Query),
            ("analyze table a", Other),
            ("Replace into b values (1)", Write),
            ("create table a (b int)", Definition),
            ("begin", Transaction),
            ("begin not atomic select 1; end", Other),
            ("start replica", Other),
            ("set session transaction read only", Transaction),
            ("set a = 1", Session),
            ("call p()", Other),
            ("/*!40101 set names utf8 */", Other),
        ] {
            assert_eq!(DIALECT.classify(sql), class, "{sql}");
        }
    }

    #[test]
    fn tells_how_much_a_statement_can_break() {
        use Destruction::*;
        let all = Risk::Destroys;
        for (sql, risk) in [
            ("select * from a for update", Risk::Reads),
            ("select replace(a, 1, 2) from b", Risk::Reads),
            ("explain delete from a", Risk::Reads),
            ("start transaction", Risk::Reads),
            ("set @a = 1", Risk::Reads),
            ("use a", Risk::Reads),
            ("set global read_only = 0", Risk::Writes),
            ("select 1 into outfile '/tmp/a'", Risk::Writes),
            (
                "insert into a values (1) on duplicate key update b = 1",
                Risk::Writes,
            ),
            ("replace into a values (1)", Risk::Writes),
            ("update a set b = 1 where c", Risk::Writes),
            ("delete from a order by b limit 1", Risk::Writes),
            (
                "alter table a drop index b, alter c drop default",
                Risk::Writes,
            ),
            ("create or replace view a as select 1", Risk::Writes),
            ("call a()", Risk::Writes),
            ("/*!50000 drop table a */", Risk::Writes),
            ("🦦", Risk::Writes),
            ("update a set b = 1 # where c", all(UpdateAll)),
            ("update `where` set b = ' where '", all(UpdateAll)),
            (
                "update a set b = (select 1 from c where d limit 1)",
                all(UpdateAll),
            ),
            ("update a join b using (c) set a.d = b.d", all(UpdateAll)),
            ("delete from a", all(DeleteAll)),
            ("with a as (select 1 where b) delete from c", all(DeleteAll)),
            ("analyze delete from a", all(DeleteAll)),
            ("truncate table a", all(Truncate)),
            ("alter table a truncate partition p", all(Truncate)),
            ("drop table a", all(Drop)),
            ("alter table a drop column b", all(Drop)),
            ("alter table a drop b", all(Drop)),
            ("alter table a drop partition p", all(Drop)),
            ("create or replace table a (b int)", all(Drop)),
        ] {
            assert_eq!(DIALECT.risk(sql), risk, "{sql}");
        }
    }

    #[test]
    fn knows_which_queries_can_be_stopped() {
        for sql in [
            "table t",
            "select * from t where (a, b) in (select 1, 2) and note = 'f(x)'",
            "select Count(*), cast(a as decimal(10, 2)) from t group by (a) -- f(x)",
            "with x as (select 1) select lower(a), IF(a, 1, 2) from x",
            "show tables",
        ] {
            assert!(DIALECT.only_reads(sql), "{sql}");
        }
        for sql in [
            "select keep(a) from t",
            "select lateral(a) from t",
            "select keep /* why */ (a) from t",
            "select app.count(a) from t",
            // With the space, it isn't the built-in one.
            "select count (a) from t",
            "select `lower`(a) from t",
            "select next value for s from t",
            "select nextval(s) from t",
            "select @a := a from t",
            "select a into @a from t",
            "select get_lock('a', 1) from t",
            "select /*! keep(a), */ a from t",
            "update t set a = 1",
            "call p()",
        ] {
            assert!(!DIALECT.only_reads(sql), "{sql}");
        }
    }

    #[test]
    fn read_only_lets_reading_through() {
        for sql in [
            "select 1",
            "(select 1) union (select 2)",
            "with a as (select 1) select * from a for update",
            "select `update`, `insert` from a",
            "explain analyze select 1",
            "analyze select 1",
            "start transaction read only",
            "begin work",
            "set transaction isolation level serializable",
            "set @a = 1",
            "set time_zone = '+00:00'",
            "show variables like 'transaction_read_only'",
            "select @@transaction_read_only, 'read write'",
            "use a",
            "desc a",
        ] {
            assert_eq!(DIALECT.read_only_violation(sql), None, "{sql}");
        }
    }

    #[test]
    fn read_only_refuses_changes_and_ways_out() {
        for sql in [
            "insert into a values (1)",
            "/* select */ delete from a",
            "replace into a values (1)",
            "with a as (select 1) update b set c = 1",
            "explain analyze delete from a",
            "analyze update a set b = 1",
            "analyze table a",
            "/*! insert into a values (1) */",
            "/*M! insert into a values (1) */",
            "select 1 /*!50000 into outfile '/tmp/a' */",
            "select 1 into outfile '/tmp/a'",
            "select 1 into /**/ dumpfile '/tmp/a'",
            "create table a (b int)",
            "truncate a",
            "do f()",
            "call p()",
            "prepare a from 'insert into b values (1)'",
            "execute a",
            "execute immediate 'delete from a'",
            "handler a open",
            "load data infile 'a' into table b",
            "lock tables a write",
            "flush tables",
            "kill 1",
            "xa start 'a'",
            "begin not atomic delete from a; end",
            "start transaction read write",
            "start transaction with consistent snapshot, READ /* */ WRITE",
            "set transaction read write",
            "set session transaction read write",
            "set session transaction_read_only = 0",
            "set @@session.tx_read_only = off",
            "set `transaction_read_only` = 0",
            "set @a = 1, @@local.`transaction_read_only` = 0",
            "set statement tx_read_only = 0 for insert into a values (1)",
            "set sql_mode = 'ANSI_QUOTES'",
            "set global transaction_read_only = 0",
            "set persist max_connections = 1",
            "set password = 'a'",
            "set names gbk",
            "set default role a to b",
            "delimiter",
            "🦦",
        ] {
            assert!(DIALECT.read_only_violation(sql).is_some(), "{sql}");
        }
    }

    #[test]
    fn finds_names() {
        let found: Vec<_> = names("select a.b, `c``d` from E where 'x' -- y")
            .into_iter()
            .collect();
        assert_eq!(found, ["E", "a", "b", "c`d"]);
    }
}
