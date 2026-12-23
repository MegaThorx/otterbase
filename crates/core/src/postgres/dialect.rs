use super::keywords::KEYWORDS;
use crate::{
    TypeCategory,
    dialect::{Dialect, Keyword, LexRules, Shortened, StatementClass, TokenKind, tokens},
};

pub struct PostgresDialect;

pub const RULES: LexRules = LexRules {
    nested_comments: true,
    hash_comments: false,
    dollar_quotes: true,
    escape_strings: true,
    backslash_in_strings: false,
    double_quoted_strings: false,
    backtick_identifiers: false,
    bracket_identifiers: false,
    routine_bodies: true,
};

impl Dialect for PostgresDialect {
    fn lex_rules(&self) -> &'static LexRules {
        &RULES
    }

    fn keywords(&self) -> &'static [Keyword] {
        KEYWORDS
    }

    fn quote_identifier(&self, name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    /// Uses the E form for backslashes, which reads the same whatever
    /// `standard_conforming_strings` is set to.
    fn quote_literal(&self, text: &str) -> String {
        let quoted = text.replace('\'', "''");
        match quoted.contains('\\') {
            true => format!("E'{}'", quoted.replace('\\', "\\\\")),
            false => format!("'{quoted}'"),
        }
    }

    fn literal(&self, type_name: &str, text: &str) -> String {
        let plain = match base_type(type_name) {
            "int2" | "int4" | "int8" | "smallint" | "integer" | "bigint" | "numeric" => {
                let digits = text.strip_prefix('-').unwrap_or(text);
                let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
                [whole, fraction]
                    .iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            }
            "bool" | "boolean" => match text {
                "t" => return "true".into(),
                "f" => return "false".into(),
                _ => matches!(text, "true" | "false"),
            },
            _ => false,
        };
        match plain {
            true => text.to_owned(),
            false => self.quote_literal(text),
        }
    }

    fn printed(&self, expression: &str) -> String {
        format!("pg_catalog.format('%s', {expression})")
    }

    fn is_null(&self, expression: &str, category: TypeCategory) -> String {
        match category {
            TypeCategory::Composite | TypeCategory::Other => {
                format!("{expression} is not distinct from null")
            }
            _ => format!("{expression} is null"),
        }
    }

    fn compares_exactly(&self, type_name: &str) -> bool {
        matches!(
            base_type(type_name),
            "int2"
                | "int4"
                | "int8"
                | "smallint"
                | "integer"
                | "bigint"
                | "bool"
                | "boolean"
                | "uuid"
                | "date"
                | "timestamp"
                | "timestamptz"
                | "timestamp with time zone"
                | "timestamp without time zone"
                | "oid"
                | "bytea"
        )
    }

    fn matches_pattern(&self, text: &str, pattern: &str) -> String {
        format!("{text} ilike {}", self.quote_literal(pattern))
    }

    fn matches_regex(&self, text: &str, regex: &str) -> String {
        format!("{text} ~* {}", self.quote_literal(regex))
    }

    /// Partitions and child tables count their rows apart, hence the table.
    fn row_address(&self) -> &'static [&'static str] {
        &["tableoid", "ctid"]
    }

    fn shortened(
        &self,
        column: &str,
        type_name: &str,
        category: TypeCategory,
        limit: usize,
    ) -> Option<Shortened> {
        // The size of text and bytes is known without reading them.
        let size = match base_type(type_name) {
            "text" | "varchar" | "character varying" | "bytea" if !type_name.ends_with("[]") => {
                format!("octet_length({column})")
            }
            _ => match category {
                TypeCategory::Json
                | TypeCategory::Xml
                | TypeCategory::Array
                | TypeCategory::Binary
                | TypeCategory::Composite
                | TypeCategory::Geometry
                | TypeCategory::Other
                | TypeCategory::Text => format!("pg_column_size({column})"),
                _ => return None,
            },
        };
        let printed = self.printed(column);
        let start = match base_type(type_name) {
            "bytea" if category == TypeCategory::Binary => {
                self.printed(&format!("substring({column} from 1 for {SHOWN_WHEN_CUT})"))
            }
            _ => format!("left({printed}, {SHOWN_WHEN_CUT})"),
        };
        let is_null = self.is_null(column, category);
        let is_cut = format!("coalesce({size} > {limit}, false)");
        Some(Shortened {
            value: format!(
                "case when {is_null} then null when {is_cut} then {start} else {printed} end"
            ),
            is_cut,
        })
    }

    /// Without a limit in the statement, the server would rather sort a whole
    /// table than start to read it in the order of an index.
    fn prepare_browsing(&self) -> Option<&'static str> {
        Some("set enable_sort = off")
    }

    fn prepare_saving(&self) -> Option<&'static str> {
        Some("set local lock_timeout = '10s'")
    }

    fn text_settings(&self) -> Option<&'static str> {
        Some(
            "select current_setting('DateStyle'), current_setting('TimeZone'), \
             current_setting('IntervalStyle'), current_setting('bytea_output'), \
             current_setting('extra_float_digits'), current_setting('lc_monetary'), \
             current_setting('xmloption')",
        )
    }

    fn type_category(&self, type_name: &str) -> TypeCategory {
        use TypeCategory::*;
        if type_name.ends_with("[]") {
            return Array;
        }
        let base = base_type(type_name);
        match base {
            "int2" | "int4" | "int8" | "smallint" | "integer" | "bigint" | "numeric" | "float4"
            | "float8" | "real" | "double precision" | "money" | "oid" => Number,
            "text" | "varchar" | "character varying" | "bpchar" | "character" | "char"
            | "\"char\"" | "name" | "citext" => Text,
            "bool" | "boolean" => Boolean,
            "date" | "time" | "timetz" | "timestamp" | "timestamptz" => DateTime,
            _ if base.starts_with("time") => DateTime,
            _ if base.starts_with("interval") => Interval,
            "json" | "jsonb" | "jsonpath" => Json,
            "xml" => Xml,
            "bytea" | "bit" | "varbit" | "bit varying" => Binary,
            "uuid" => Uuid,
            "int4range" | "int8range" | "numrange" | "tsrange" | "tstzrange" | "daterange"
            | "int4multirange" | "int8multirange" | "nummultirange" | "tsmultirange"
            | "tstzmultirange" | "datemultirange" => Range,
            "point" | "line" | "lseg" | "box" | "path" | "polygon" | "circle" | "geometry"
            | "geography" => Geometry,
            "inet" | "cidr" | "macaddr" | "macaddr8" => Network,
            "record" => Composite,
            _ => Other,
        }
    }

    fn search_path_query(&self) -> Option<&'static str> {
        Some(
            "select path.name from unnest(pg_catalog.current_schemas(true)) \
             with ordinality as path (name, place) order by path.place",
        )
    }

    fn classify(&self, statement: &str) -> StatementClass {
        let words = Words::of(statement);
        match words.at(0) {
            "select" | "table" | "values" | "show" | "fetch" => StatementClass::Query,
            "with" if words.changes_rows() => StatementClass::Write,
            "with" => StatementClass::Query,
            "explain" if words.has("analyze") && words.changes_rows() => StatementClass::Write,
            "explain" => StatementClass::Query,
            "insert" | "update" | "delete" | "merge" => StatementClass::Write,
            "copy" if words.has("from") => StatementClass::Write,
            "copy" => StatementClass::Query,
            "create" | "alter" | "drop" | "truncate" | "comment" | "grant" | "revoke"
            | "reassign" | "security" | "import" | "refresh" => StatementClass::Definition,
            "begin" | "start" | "commit" | "end" | "rollback" | "abort" | "savepoint"
            | "release" => StatementClass::Transaction,
            "set" | "reset" | "discard" | "listen" | "unlisten" | "prepare" | "deallocate"
            | "declare" | "close" | "move" => StatementClass::Session,
            _ => StatementClass::Other,
        }
    }

    fn only_reads(&self, statement: &str) -> bool {
        if self.classify(statement) != StatementClass::Query {
            return false;
        }
        let tokens: Vec<_> = tokens(statement, &RULES)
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
                    let is_builtin =
                        before(2) != "." || before(3).eq_ignore_ascii_case("pg_catalog");
                    let name = before(1).to_ascii_lowercase();
                    is_builtin && HARMLESS_BEFORE_PARENTHESIS.contains(&name.as_str())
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
        // Everything that isn't known to only read is refused.
        let reads = match first {
            "" | "select" | "table" | "values" | "show" | "with" | "explain" | "begin"
            | "start" | "commit" | "end" | "rollback" | "abort" | "savepoint" | "release"
            | "set" | "reset" | "discard" | "listen" | "unlisten" | "prepare" | "execute"
            | "deallocate" | "declare" | "fetch" | "move" | "close" => true,
            // Copying to a file or program would write on the server.
            "copy" => words.has_sequence(&["to", "stdout"]),
            _ => false,
        };
        if !reads || words.changes_rows() {
            let what = match first {
                "with" | "explain" | "prepare" => "this statement changes data".to_owned(),
                _ => format!("{} isn't allowed.", first.to_uppercase()),
            };
            return refuse(what.trim_end_matches('.')).map(|text| text + ".");
        }
        let switches_mode = words.has_sequence(&["read", "write"])
            || (matches!(first, "set" | "reset")
                && words.has_any(&["transaction_read_only", "default_transaction_read_only"]));
        if switches_mode || words.has("set_config") || words.escaped_name {
            return refuse("statements that could switch that off aren't allowed.");
        }
        None
    }
}

/// Characters left of a value that is too long to show.
const SHOWN_WHEN_CUT: usize = 1000;

/// `numeric(10,2)` as `numeric`. An array keeps the name of its items.
fn base_type(type_name: &str) -> &str {
    if type_name.ends_with("[]") {
        return type_name;
    }
    type_name.split('(').next().unwrap_or_default().trim_end()
}

/// Keywords, types, and built-in functions without side effects. What is
/// missing here only makes the rest of a long result slower to skip.
#[rustfmt::skip]
const HARMLESS_BEFORE_PARENTHESIS: &[&str] = &[
    // Keywords
    "all", "and", "any", "array", "as", "between", "by", "case", "cube", "distinct", "else", "except",
    "exists", "filter", "from", "group", "having", "in", "intersect", "is", "join", "lateral",
    "like", "ilike", "limit", "materialized", "not", "offset", "on", "or", "over", "rollup",
    "select", "sets", "some", "then", "union", "using", "values", "when", "where", "within",
    // Types
    "bit", "char", "character", "decimal", "interval", "numeric", "time", "timestamp",
    "timestamptz", "varchar", "varying",
    // Aggregates and window functions
    "array_agg", "avg", "bool_and", "bool_or", "count", "cume_dist", "dense_rank", "every",
    "first_value", "json_agg", "json_object_agg", "jsonb_agg", "jsonb_object_agg", "lag",
    "last_value", "lead", "max", "min", "mode", "nth_value", "ntile", "percent_rank",
    "percentile_cont", "percentile_disc", "rank", "row_number", "stddev", "string_agg", "sum",
    "variance",
    // Values
    "abs", "age", "array_length", "array_position", "array_to_string", "btrim", "cardinality",
    "cast", "ceil", "ceiling", "coalesce", "concat", "concat_ws", "date_bin", "date_part",
    "date_trunc", "exp", "extract", "floor", "format", "generate_series", "greatest", "initcap",
    "json_array_elements", "json_build_array", "json_build_object", "jsonb_array_elements",
    "jsonb_array_length", "jsonb_build_array", "jsonb_build_object", "jsonb_each",
    "jsonb_each_text", "jsonb_object_keys", "jsonb_path_query", "jsonb_typeof", "least", "left",
    "length", "ln", "log", "lower", "lpad", "ltrim", "make_date", "make_interval", "md5", "mod",
    "now", "nullif", "octet_length", "overlay", "position", "power", "random", "regexp_matches",
    "regexp_replace", "regexp_split_to_table", "repeat", "replace", "reverse", "right", "round",
    "row", "row_to_json", "rpad", "rtrim", "sign", "split_part", "sqrt", "starts_with",
    "string_to_array", "strpos", "substr", "substring", "to_char", "to_date", "to_json",
    "to_jsonb", "to_number", "to_timestamp", "translate", "trim", "trunc", "unnest", "upper",
];

/// The words of a statement, lower case, with everything else as `""`.
/// Quoted names are included without their quotes.
struct Words {
    words: Vec<String>,
    /// A name is written with Unicode escapes, so it can't be read here.
    escaped_name: bool,
}

const ROW_CHANGES: [&str; 4] = ["insert", "update", "delete", "merge"];

impl Words {
    fn of(statement: &str) -> Self {
        let mut words = Vec::new();
        let mut escaped_name = false;
        for token in tokens(statement, &RULES) {
            let text = &statement[token.range];
            match token.kind {
                TokenKind::Comment => {}
                TokenKind::Word => words.push(text.to_ascii_lowercase()),
                TokenKind::QuotedIdentifier => {
                    escaped_name |= !text.starts_with('"') && text.contains('\\');
                    // Quoted, it is a name and never a keyword.
                    let name = text.trim_matches('"').to_ascii_lowercase();
                    words.push(match ROW_CHANGES.contains(&name.as_str()) {
                        true => String::new(),
                        false => name,
                    });
                }
                // `(select 1)` and `((select 1))` are queries.
                TokenKind::Symbol if words.is_empty() && text == "(" => {}
                _ => words.push(String::new()),
            }
        }
        Self {
            words,
            escaped_name,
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

    /// Whether a part of the statement inserts, updates, deletes, or merges.
    /// These words can also be column names, so what follows is checked too.
    fn changes_rows(&self) -> bool {
        match self.at(0) {
            word if ROW_CHANGES.contains(&word) => return true,
            "with" | "explain" | "prepare" => {}
            _ => return false,
        }
        let words = &self.words;
        (1..words.len()).any(|ix| {
            // Only after a parenthesis, another symbol, or a leading keyword.
            let starts = matches!(
                words[ix - 1].as_str(),
                "" | "analyze" | "verbose" | "explain" | "as"
            );
            let next = words.get(ix + 1).map_or("", String::as_str);
            starts
                && match words[ix].as_str() {
                    "insert" | "merge" => next == "into",
                    "delete" => next == "from",
                    "update" => !next.is_empty() && !matches!(next, "from" | "as"),
                    _ => false,
                }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALECT: PostgresDialect = PostgresDialect;

    #[test]
    fn knows_which_queries_can_be_stopped() {
        let only_reads = |sql: &str| PostgresDialect.only_reads(sql);
        for sql in [
            "table t",
            "select * from t where (a, b) in (select 1, 2) and note = 'f(x)'",
            "select Count(*), a::numeric(10, 2) from t as x(a, b) group by (a)",
            "with x as (select 1) select pg_catalog.lower(a) from x -- f(x)",
        ] {
            assert!(only_reads(sql), "{sql}");
        }
        for sql in [
            "select keep(a) from t",
            "select keep /* why */ (a) from t",
            "select app.count(a) from t",
            "select \"Keep\"(a) from t",
            "select nextval('s') from t",
            "with x as (insert into t values (1) returning a) select * from x",
            "update t set a = 1 returning a",
        ] {
            assert!(!only_reads(sql), "{sql}");
        }
    }

    #[test]
    fn keywords_are_sorted() {
        assert!(KEYWORDS.is_sorted_by(|a, b| a.word < b.word));
        assert!(DIALECT.keyword("SELECT").unwrap().reserved);
        assert!(DIALECT.keyword("otter").is_none());
    }

    #[test]
    fn quoting() {
        assert_eq!(DIALECT.quote_identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(DIALECT.quote_literal("it's"), "'it''s'");
        assert_eq!(DIALECT.quote_literal(r"\'"), r"E'\\'''");
        assert_eq!(DIALECT.identifier("orders_2"), "orders_2");
        for name in ["Orders", "select", "2a", "", "a b", "é", "a$"] {
            assert_eq!(DIALECT.identifier(name), format!("\"{name}\""));
        }
        assert_eq!(DIALECT.qualified_name("a.b", "c"), "\"a.b\".\"c\"");
    }

    #[test]
    fn literals_need_quotes_unless_they_read_the_same() {
        for (type_name, text, literal) in [
            ("int4", "-5", "-5"),
            ("numeric(10,2)", "1.50", "1.50"),
            ("numeric", "NaN", "'NaN'"),
            ("numeric", "1e5", "'1e5'"),
            ("integer", "1; drop table a", "'1; drop table a'"),
            ("integer", "", "''"),
            ("integer", "-", "'-'"),
            // Compared as a number, it would become another one.
            ("real", "0.1", "'0.1'"),
            ("bool", "t", "true"),
            ("boolean", "maybe", "'maybe'"),
            ("integer[]", "{1}", "'{1}'"),
            ("varchar(3)", "abcd", "'abcd'"),
        ] {
            assert_eq!(DIALECT.literal(type_name, text), literal, "{type_name}");
        }
    }

    #[test]
    fn classifies() {
        use StatementClass::*;
        for (sql, class) in [
            ("select 1", Query),
            ("/* a */ ( (select 1))", Query),
            ("with a as (select 1) select * from a", Query),
            (
                "with a as (delete from b returning *) select * from a",
                Write,
            ),
            ("with a as (select 1) insert into b select 1", Write),
            ("explain update b set c = 1", Query),
            ("explain analyze update b set c = 1", Write),
            ("Update b set c = 1", Write),
            ("create table a ()", Definition),
            ("begin", Transaction),
            ("set a = 1", Session),
            ("vacuum", Other),
        ] {
            assert_eq!(DIALECT.classify(sql), class, "{sql}");
        }
    }

    #[test]
    fn read_only_lets_reading_through() {
        for sql in [
            "select 1",
            "(select 1) union (select 2)",
            "table a",
            "with a as (select 1) select * from a",
            "with a as (select (update), delete, merge from b) select * from a",
            "explain (analyze) select 1",
            "explain select \"insert\" from a",
            "begin isolation level repeatable read read only",
            "show transaction_read_only",
            "select current_setting('transaction_read_only')",
            "set search_path = a",
            "reset all",
            "copy a to stdout",
            "select 'read write'",
        ] {
            assert_eq!(DIALECT.read_only_violation(sql), None, "{sql}");
        }
    }

    #[test]
    fn read_only_refuses_changes_and_ways_out() {
        for sql in [
            "insert into a values (1)",
            "/* select */ delete from a",
            "with a as (insert into b values (1) returning *) select * from a",
            "with a as materialized (update b set c = 1 returning *) select * from a",
            "with a as (select 1) delete from b",
            "explain analyze delete from a",
            "explain (analyze) update a set b = 1",
            "prepare a as insert into b values (1)",
            "create table a ()",
            "truncate a",
            "do $$ begin end $$",
            "call a()",
            "vacuum",
            "copy a from stdin",
            "copy a to '/tmp/a'",
            "copy a to program 'cat'",
            "begin read write",
            "start transaction isolation level serializable, read /* */ write",
            "set transaction read write",
            "set session characteristics as transaction read write",
            "set transaction_read_only = off",
            "set session \"default_transaction_read_only\" to off",
            "reset default_transaction_read_only",
            "select set_config('default_transaction_read_only', 'off', false)",
            "select pg_catalog.\"set_config\"('a', 'b', false)",
            "select U&\"set\\005fconfig\"('a', 'b', false)",
            "🦦",
        ] {
            assert!(DIALECT.read_only_violation(sql).is_some(), "{sql}");
        }
    }
}
