use super::{
    compare::PostgresRows,
    ddl::PostgresDdl,
    debug,
    grammar::GRAMMAR,
    introspect,
    keywords::{KEYWORDS, NOT_FOR_FUNCTIONS},
    vocabulary::VOCABULARY,
};
use crate::{
    QueryError, ServerInfo, TypeCategory,
    catalog::{ObjectKind, ObjectName, ObjectRef, RelationKind, RoutineKind},
    compare::RowDialect,
    ddl::DdlWriter,
    dialect::{
        Destruction, Dialect, Keyword, LexRules, Merge, MergeSql, OnConflict, Risk, Shortened,
        StatementClass, TokenKind, ValueKind, Vocabulary, tokens,
    },
    sql::check::Grammar,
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
    mysql: false,
    sqlite: false,
};

impl Dialect for PostgresDialect {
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

    /// Uses the E form for backslashes, which reads the same whatever
    /// `standard_conforming_strings` is set to.
    fn quote_literal(&self, text: &str) -> String {
        let quoted = text.replace('\'', "''");
        match quoted.contains('\\') {
            true => format!("E'{}'", quoted.replace('\\', "\\\\")),
            false => format!("'{quoted}'"),
        }
    }

    fn needs_quotes(&self, word: &str) -> bool {
        self.keyword(word).is_some_and(|keyword| keyword.reserved)
            || NOT_FOR_FUNCTIONS.binary_search(&word).is_ok()
    }

    fn rows(&self) -> Option<&'static dyn RowDialect> {
        Some(&PostgresRows)
    }

    fn ddl(&self) -> Option<&'static dyn DdlWriter> {
        Some(&PostgresDdl)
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

    fn printed(&self, expression: &str, _: &str) -> String {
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
        let printed = self.printed(column, type_name);
        let start = match base_type(type_name) {
            "bytea" if category == TypeCategory::Binary => self.printed(
                &format!("substring({column} from 1 for {SHOWN_WHEN_CUT})"),
                type_name,
            ),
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

    fn bulk_load(&self, table: &str, columns: &[String]) -> Option<String> {
        let columns = columns.join(", ");
        Some(format!(
            "copy {table} ({columns}) from stdin (format text, encoding 'UTF8')"
        ))
    }

    fn bulk_row(&self, row: &[Option<&str>], out: &mut Vec<u8>) {
        for (ix, value) in row.iter().enumerate() {
            if ix > 0 {
                out.push(b'\t');
            }
            let Some(value) = value else {
                out.extend_from_slice(b"\\N");
                continue;
            };
            let bytes = value.as_bytes();
            let mut written = 0;
            for (ix, byte) in bytes.iter().enumerate() {
                let escaped = match byte {
                    b'\\' => b'\\',
                    b'\n' => b'n',
                    b'\r' => b'r',
                    b'\t' => b't',
                    _ => continue,
                };
                out.extend_from_slice(&bytes[written..ix]);
                out.extend_from_slice(&[b'\\', escaped]);
                written = ix + 1;
            }
            out.extend_from_slice(&bytes[written..]);
        }
        out.push(b'\n');
    }

    fn merge(&self, merge: &Merge) -> Option<MergeSql> {
        const NUMBER: &str = "\"otterbase row number\"";
        let table = "pg_temp.\"otterbase_import\"";
        let names = merge.columns.join(", ");
        let into = format!("insert into {} ({names})", merge.table);
        let overriding = match merge.overrides_identity {
            true => " overriding system value",
            false => "",
        };
        let all = format!("{into}{overriding} select {names} from {table} order by {NUMBER}");
        let merged = match &merge.on_conflict {
            OnConflict::Fail => all,
            OnConflict::Skip => format!("{all} on conflict do nothing"),
            OnConflict::Update(key) => {
                let set = merge.columns.iter().filter(|name| !key.contains(name));
                let set: Vec<_> = set
                    .map(|name| format!("{name} = excluded.{name}"))
                    .collect();
                let action = match set.is_empty() {
                    true => "nothing".to_owned(),
                    false => format!("update set {}", set.join(", ")),
                };
                let key = key.join(", ");
                format!(
                    "{into}{overriding} select distinct on ({key}) {names} from {table} \
                     order by {key}, {NUMBER} desc on conflict ({key}) do {action}"
                )
            }
        };
        let mut columns = merge.columns.to_vec();
        columns.push(NUMBER.to_owned());
        Some(MergeSql {
            create: format!(
                "create temp table \"otterbase_import\" on commit delete rows as \
                 select {names}, 0::bigint as {NUMBER} from {} with no data",
                merge.table
            ),
            table: table.to_owned(),
            columns,
            merge: merged,
            clear: format!("truncate {table}"),
        })
    }

    fn is_row_error(&self, error: &QueryError) -> bool {
        match error.code.as_deref().unwrap_or_default() {
            // `RAISE`, and the check of a view.
            "P0001" | "44000" => true,
            // A row policy, which has the code of any missing permission.
            "42501" => error.message.contains("row-level security"),
            code => code.starts_with("22") || code.starts_with("23"),
        }
    }

    fn continue_sequence(&self, table: &ObjectName, name: &str) -> Option<String> {
        let table = self.qualified_name(&table.schema, &table.name);
        let column = self.quote_identifier(name);
        Some(format!(
            "SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence({}, {})::regclass, max({column})) \
             FROM {table} HAVING max({column}) >= 1",
            self.quote_literal(&table),
            self.quote_literal(name),
        ))
    }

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
            ValueKind::DateTimeZone => "timestamptz",
            ValueKind::Uuid => "uuid",
            ValueKind::Json => "jsonb",
            ValueKind::Text => "text",
        }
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

    fn grammar(&self, _server: Option<&ServerInfo>) -> Option<&'static Grammar> {
        Some(&GRAMMAR)
    }

    fn search_path_query(&self) -> Option<&'static str> {
        Some(
            "select path.name from unnest(pg_catalog.current_schemas(true)) \
             with ordinality as path (name, place) order by path.place",
        )
    }

    fn default_search_path_query(&self) -> Option<&'static str> {
        Some(DEFAULT_SEARCH_PATH)
    }

    fn rename(&self, object: &ObjectRef, new: &str) -> Option<String> {
        let name = self.qualified_name(&object.name.schema, &object.name.name);
        let new = self.identifier(new);
        let detail = object.detail.as_deref();
        let what = match object.kind {
            ObjectKind::Schema => {
                let schema = self.quote_identifier(&object.name.schema);
                return Some(format!("alter schema {schema} rename to {new}"));
            }
            // `alter table` takes any of them.
            ObjectKind::Column => {
                let column = self.quote_identifier(detail?);
                return Some(format!(
                    "alter table {name} rename column {column} to {new}"
                ));
            }
            ObjectKind::Relation(RelationKind::View) => "view",
            ObjectKind::Relation(RelationKind::MaterializedView) => "materialized view",
            ObjectKind::Relation(RelationKind::ForeignTable) => "foreign table",
            ObjectKind::Relation(_) => "table",
            ObjectKind::Routine(kind) => {
                let kind = match kind {
                    RoutineKind::Procedure => "procedure",
                    RoutineKind::Aggregate => "aggregate",
                    _ => "function",
                };
                let arguments = detail.unwrap_or_default();
                // `count(*)` has no arguments.
                let arguments = match (kind, arguments) {
                    ("aggregate", "") => "*",
                    (_, arguments) => arguments,
                };
                return Some(format!("alter {kind} {name}({arguments}) rename to {new}"));
            }
            _ => return None,
        };
        Some(format!("alter {what} {name} rename to {new}"))
    }

    fn examining_settings(&self) -> Option<&'static str> {
        Some("set lock_timeout = '100ms'; set statement_timeout = '2s'")
    }

    fn certain_mistake(&self, error: &QueryError) -> Option<String> {
        if error.code.as_deref() != Some("42601") {
            return None;
        }
        // `ERROR: something (42601)`
        let message = error.message.lines().next()?;
        let message = message.split_once(": ").map_or(message, |(_, rest)| rest);
        let (text, _) = message.trim_end_matches(')').rsplit_once(" (")?;
        Some(text.to_owned())
    }

    fn names_query(&self, names: &[&str]) -> Option<String> {
        let names: Vec<_> = names.iter().map(|name| self.quote_literal(name)).collect();
        let names = names.join(", ");
        Some(format!(
            "\
select 'schema', nspname, '', '' from pg_catalog.pg_namespace
where nspname in ({names}) and nspname !~ '^pg_(toast|temp)'
union all
select 'relation', n.nspname, c.relname,
       (select string_agg(a.attname, ',' order by a.attnum) from pg_catalog.pg_attribute a
        where a.attrelid = c.oid and a.attnum > 0 and not a.attisdropped)
from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where c.relname in ({names}) and c.relkind in ('r', 'p', 'v', 'm', 'f')
union all
select distinct 'routine', n.nspname, p.proname, ''
from pg_catalog.pg_proc p join pg_catalog.pg_namespace n on n.oid = p.pronamespace
where p.proname in ({names})"
        ))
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

    fn risk(&self, statement: &str) -> Risk {
        let words = Words::of(statement);
        let first = words.at(0);
        let destroys = match first {
            "truncate" => Some(Destruction::Truncate),
            "drop" => Some(Destruction::Drop),
            "alter" if words.drops_part() => Some(Destruction::Drop),
            // Runs nothing yet.
            "prepare" => None,
            "explain" if !words.has("analyze") => None,
            _ => words.changes_every_row(),
        };
        if let Some(destruction) = destroys {
            return Risk::Destroys(destruction);
        }
        let writes = match self.classify(statement) {
            StatementClass::Write | StatementClass::Definition | StatementClass::Other => true,
            StatementClass::Query => match first {
                // To a file on the server, or with a statement that changes rows.
                "copy" => !words.has_sequence(&["to", "stdout"]) || words.changes_rows(),
                "explain" => words.has("analyze") && words.has_any(&["create", "into"]),
                _ => words.creates_table(),
            },
            StatementClass::Transaction | StatementClass::Session => false,
        };
        match writes {
            true => Risk::Writes,
            false => Risk::Reads,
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
        if OUR_OWN.contains(&statement.trim()) {
            return None;
        }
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

/// The change ends with the statement. The case makes sure that it comes before
/// the question.
const DEFAULT_SEARCH_PATH: &str = "select path.name from (select \
    set_config('search_path', reset_val, true) as set \
    from pg_catalog.pg_settings where name = 'search_path' offset 0) as changed, \
    lateral unnest(case when changed.set is null then null \
    else pg_catalog.current_schemas(true) end) with ordinality as path (name, place) \
    order by path.place";

/// What the app itself has to run on read-only connections, too. None of it
/// changes data, but others like it could, so only exactly these are let
/// through.
const OUR_OWN: &[&str] = &[debug::NOTHING, introspect::PREPARE, DEFAULT_SEARCH_PATH];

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
    /// How many parentheses are open around each word.
    depths: Vec<usize>,
    /// A name is written with Unicode escapes, so it can't be read here.
    escaped_name: bool,
}

const ROW_CHANGES: [&str; 4] = ["insert", "update", "delete", "merge"];
/// Words that mean nothing here when they are quoted.
const NEVER_NAMES: [&str; 6] = ["insert", "update", "delete", "merge", "where", "into"];

impl Words {
    fn of(statement: &str) -> Self {
        let mut words = Vec::new();
        let mut depths = Vec::new();
        let mut depth = 0_usize;
        let mut escaped_name = false;
        for token in tokens(statement, &RULES) {
            let text = &statement[token.range];
            if token.kind == TokenKind::Symbol {
                match text {
                    "(" => depth += 1,
                    ")" => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            match token.kind {
                TokenKind::Comment => {}
                TokenKind::Word => words.push(text.to_ascii_lowercase()),
                TokenKind::QuotedIdentifier => {
                    escaped_name |= !text.starts_with('"') && text.contains('\\');
                    // Quoted, it is a name and never a keyword.
                    let name = text.trim_matches('"').to_ascii_lowercase();
                    words.push(match NEVER_NAMES.contains(&name.as_str()) {
                        true => String::new(),
                        false => name,
                    });
                }
                // `(select 1)` and `((select 1))` are queries.
                TokenKind::Symbol if words.is_empty() && text == "(" => {}
                _ => words.push(String::new()),
            }
            depths.resize(words.len(), depth);
        }
        Self {
            words,
            depths,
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
    fn changes_rows(&self) -> bool {
        self.row_changes().next().is_some()
    }

    /// Where the statement or a part of it inserts, updates, deletes, or
    /// merges. These words can also be column names, so what stands around
    /// them is checked too.
    fn row_changes(&self) -> impl Iterator<Item = usize> {
        let words = &self.words;
        let has_parts = matches!(self.at(0), "with" | "explain" | "prepare" | "copy");
        (0..words.len()).filter(move |&ix| {
            if ix == 0 {
                return ROW_CHANGES.contains(&self.at(0));
            }
            // Only after a parenthesis, another symbol, or a leading keyword.
            let starts = has_parts
                && matches!(
                    self.at(ix - 1),
                    "" | "analyze" | "verbose" | "explain" | "as"
                );
            let next = self.at(ix + 1);
            starts
                && match self.at(ix) {
                    "insert" | "merge" => next == "into",
                    "delete" => next == "from",
                    "update" => !next.is_empty() && !matches!(next, "from" | "as"),
                    _ => false,
                }
        })
    }

    /// Looks for an update or delete without a condition of its own.
    fn changes_every_row(&self) -> Option<Destruction> {
        self.row_changes().find_map(|start| {
            let destruction = match self.at(start) {
                "update" => Destruction::UpdateAll,
                "delete" => Destruction::DeleteAll,
                _ => return None,
            };
            let depth = self.depths[start];
            let own = (start..self.words.len())
                .take_while(|&ix| self.depths[ix] >= depth)
                .filter(|&ix| self.depths[ix] == depth);
            let mut own = own.map(|ix| self.at(ix));
            (!own.any(|word| word == "where")).then_some(destruction)
        })
    }

    /// Whether `ALTER` drops something that holds data, such as a column. A
    /// default or a constraint can be added again.
    fn drops_part(&self) -> bool {
        self.words.iter().enumerate().any(|(ix, word)| {
            word == "drop"
                && !matches!(
                    self.at(ix + 1),
                    "default" | "not" | "expression" | "identity" | "constraint"
                )
        })
    }

    /// `SELECT … INTO`
    fn creates_table(&self) -> bool {
        let words = self.words.iter().zip(&self.depths);
        matches!(self.at(0), "select" | "with")
            && words
                .into_iter()
                .any(|(word, depth)| word == "into" && *depth == 0)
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
        assert!(NOT_FOR_FUNCTIONS.is_sorted());
        assert!(DIALECT.keyword("SELECT").unwrap().reserved);
        assert!(DIALECT.keyword("otter").is_none());
    }

    #[test]
    fn quoting() {
        assert_eq!(DIALECT.quote_identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(DIALECT.quote_literal("it's"), "'it''s'");
        assert_eq!(DIALECT.quote_literal(r"\'"), r"E'\\'''");
        for name in ["orders_2", "name", "comment"] {
            assert_eq!(DIALECT.identifier(name), name);
        }
        for name in ["Orders", "select", "values", "2a", "", "a b", "é", "a$"] {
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
    fn tells_how_much_a_statement_can_break() {
        use Destruction::*;
        let all = |what| Risk::Destroys(what);
        for (sql, risk) in [
            ("select 1", Risk::Reads),
            ("select * from a for update", Risk::Reads),
            ("select \"into\" from a", Risk::Reads),
            ("with a as (select 1) select * from a", Risk::Reads),
            ("explain delete from a", Risk::Reads),
            ("prepare a as delete from b", Risk::Reads),
            ("begin", Risk::Reads),
            ("set a = 1", Risk::Reads),
            ("copy a to stdout", Risk::Reads),
            ("copy a to '/tmp/a'", Risk::Writes),
            ("copy a from stdin", Risk::Writes),
            (
                "copy (delete from a where b returning *) to stdout",
                Risk::Writes,
            ),
            ("select * into a from b", Risk::Writes),
            ("insert into a select 1", Risk::Writes),
            (
                "insert into a values (1) on conflict (b) do update set c = 1",
                Risk::Writes,
            ),
            ("update a set b = 1 where c", Risk::Writes),
            ("delete from only a as x WHERE current of c", Risk::Writes),
            (
                "merge into a using b on c when matched then delete",
                Risk::Writes,
            ),
            ("create table a ()", Risk::Writes),
            (
                "alter table a alter b drop default, add c int",
                Risk::Writes,
            ),
            ("do $$ begin end $$", Risk::Writes),
            ("call a()", Risk::Writes),
            ("execute a", Risk::Writes),
            ("vacuum", Risk::Writes),
            ("🦦", Risk::Writes),
            ("update a set b = 1", all(UpdateAll)),
            ("update a set b = (select 1 from c where d)", all(UpdateAll)),
            ("update a set b = 1 -- where c", all(UpdateAll)),
            ("update a set b = ' where '", all(UpdateAll)),
            ("update \"where\" set b = 1", all(UpdateAll)),
            ("/* a */ delete from a", all(DeleteAll)),
            (
                "delete from a using (select 1 where true) b",
                all(DeleteAll),
            ),
            (
                "with a as (delete from b returning *) select * from a where c",
                all(DeleteAll),
            ),
            ("with a as (select 1 where b) delete from c", all(DeleteAll)),
            ("explain analyze delete from a", all(DeleteAll)),
            (
                "explain (analyze, buffers) update a set b = 1",
                all(UpdateAll),
            ),
            ("truncate a", all(Truncate)),
            ("drop table a", all(Drop)),
            ("alter table a drop column b", all(Drop)),
            ("alter table a drop b", all(Drop)),
        ] {
            assert_eq!(DIALECT.risk(sql), risk, "{sql}");
        }
        let found =
            crate::dialect::risks(&DIALECT, "select 1; /* a */ drop table b; insert into c;");
        assert_eq!(found, [(18..30, all(Drop)), (32..45, Risk::Writes)]);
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
            "do 'begin perform 1; end'",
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
            "do 'begin perform 2; end'",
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
