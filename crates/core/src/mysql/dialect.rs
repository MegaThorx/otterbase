use std::collections::BTreeSet;

use super::{
    compare::MySqlRows,
    ddl::{MARIADB, MYSQL, account},
    functions, grammar,
    keywords::KEYWORDS,
    split,
    vocabulary::VOCABULARY,
};
use crate::{
    QueryError, ServerInfo, TypeCategory,
    compare::RowDialect,
    data::split_offset,
    ddl::DdlWriter,
    dialect::{
        Destruction, Dialect, Isolation, Keyword, LexRules, OnConflict, Risk, Shortened, Statement,
        StatementClass, Token, TokenKind, ValueKind, Vocabulary, tokens,
    },
    sql::check::Grammar,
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
    sqlite: false,
};

/// The type without its length, and the rest behind it.
fn base_type(type_name: &str) -> (String, &str) {
    let end = type_name.find(['(', ' ']).unwrap_or(type_name.len());
    let (base, rest) = type_name.split_at(end);
    (base.to_ascii_lowercase(), rest)
}

/// The number in parentheses, such as the 5 in `bit(5)`.
fn length(rest: &str) -> Option<usize> {
    let (length, _) = rest.strip_prefix('(')?.split_once([')', ','])?;
    length.parse().ok()
}

/// Whether a result shows the bytes of this type, as `0x` and their digits.
fn is_bytes(base: &str) -> bool {
    matches!(
        base,
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "vector"
    ) || MySqlDialect.type_category(base) == TypeCategory::Geometry
}

/// Whether MySQL keeps it as an approximate number.
pub(super) fn is_approximate(type_name: &str) -> bool {
    matches!(base_type(type_name).0.as_str(), "float" | "double" | "real")
}

/// Characters left of a value that is too long to show.
const SHOWN_WHEN_CUT: usize = 1000;

/// The labels of `enum('a','it''s')`, or `None` for another type.
pub(super) fn labels(type_name: &str) -> Option<Vec<String>> {
    let (base, _) = base_type(type_name);
    if base != "enum" {
        return None;
    }
    let mut labels = Vec::new();
    let mut chars = type_name["enum(".len()..].chars().peekable();
    while chars.next() == Some('\'') {
        let mut label = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\'' if chars.next_if_eq(&'\'').is_none() => break,
                '\\' => label.extend(chars.next().map(|escaped| match escaped {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '0' => '\0',
                    other => other,
                })),
                c => label.push(c),
            }
        }
        labels.push(label);
        // The comma, or the parenthesis at the end.
        chars.next();
    }
    Some(labels)
}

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

    fn literal(&self, type_name: &str, text: &str) -> String {
        let (base, _) = base_type(type_name);
        let digits = text.strip_prefix('-').unwrap_or(text);
        let is_number = |text: &str| {
            let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
            [whole, fraction]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        };
        match base.as_str() {
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal"
            | "numeric" | "year"
                if is_number(digits) =>
            {
                text.to_owned()
            }
            // As a string it would be the bytes of these digits.
            "bit" if !text.is_empty() && text.bytes().all(|b| matches!(b, b'0' | b'1')) => {
                format!("b'{text}'")
            }
            // Otherwise it is compared as a `double`, which it never equals.
            "float" if text.parse().is_ok_and(f64::is_finite) => {
                format!("cast({} as float)", self.quote_literal(text))
            }
            // Not every server reads the offset.
            "timestamp" => match split_offset(text) {
                Some((local, offset)) => format!(
                    "convert_tz({}, '{offset}', @@session.time_zone)",
                    self.quote_literal(local)
                ),
                None => self.quote_literal(text),
            },
            base if is_bytes(base) => match text.strip_prefix("0x") {
                // The server refuses an odd number of digits.
                Some(hex) if hex.bytes().all(|b| b.is_ascii_hexdigit()) => format!("x'{hex}'"),
                // Such as `POINT(1 2)`, with `SRID=4326;` before it if need be.
                _ if self.type_category(base) == TypeCategory::Geometry => {
                    let place = text.strip_prefix("SRID=").and_then(|t| t.split_once(';'));
                    let srid = place.and_then(|(srid, _)| srid.parse::<u32>().ok());
                    let shape = place.filter(|_| srid.is_some()).map_or(text, |(_, s)| s);
                    let text = self.quote_literal(text);
                    // MariaDB makes `NULL` of what it can't read, but refuses to
                    // store text.
                    format!(
                        "ifnull(st_geomfromtext({}, {}), {text})",
                        self.quote_literal(shape),
                        srid.unwrap_or(0)
                    )
                }
                _ => self.quote_literal(text),
            },
            _ => self.quote_literal(text),
        }
    }

    fn bytes_prefix(&self) -> &'static str {
        "0x"
    }

    fn printed(&self, expression: &str, type_name: &str) -> String {
        let (base, rest) = base_type(type_name);
        match base.as_str() {
            "bit" => {
                let length = length(rest).unwrap_or(1);
                format!("lpad(bin({expression} + 0), {length}, '0')")
            }
            base if is_bytes(base) => format!("concat('0x', hex({expression}))"),
            _ => format!("cast({expression} as char)"),
        }
    }

    /// Compares bytes, as a collation finds different texts equal.
    fn prints(&self, expression: &str, type_name: &str, text: &str) -> String {
        let printed = self.printed(expression, type_name);
        format!("cast({printed} as binary) = {}", self.quote_literal(text))
    }

    fn guesses_numbers(&self) -> bool {
        true
    }

    /// Not `float`, which shows fewer digits than it has. Not `timestamp`, as
    /// two of them look the same when the clock is set back.
    fn compares_exactly(&self, type_name: &str) -> bool {
        matches!(
            base_type(type_name).0.as_str(),
            "tinyint"
                | "smallint"
                | "mediumint"
                | "int"
                | "integer"
                | "bigint"
                | "decimal"
                | "numeric"
                | "year"
                | "bit"
                | "date"
                | "time"
                | "datetime"
                | "binary"
                | "varbinary"
                | "tinyblob"
                | "blob"
                | "mediumblob"
                | "longblob"
                | "uuid"
                | "inet4"
                | "inet6"
        )
    }

    fn has_exact_keys(&self) -> bool {
        false
    }

    /// MariaDB has it, but not for `update`.
    fn has_returning(&self) -> bool {
        false
    }

    /// A 0 also asks for a number, unless the session is set up otherwise.
    fn numbered(&self, given: Option<&str>) -> String {
        match given {
            None => "last_insert_id()".into(),
            Some(text) if text.trim_matches('\'').trim().parse() == Ok(0.0) => {
                "if(find_in_set('NO_AUTO_VALUE_ON_ZERO', @@sql_mode), 0, last_insert_id())".into()
            }
            Some(text) => text.to_owned(),
        }
    }

    fn insert_defaults(&self) -> &'static str {
        "() values ()"
    }

    fn read_latest(&self) -> &'static str {
        "\nfor update"
    }

    /// The server counts only rows that are different now, but it also says
    /// `Rows matched: 1  Changed: 0  Warnings: 0`, in its own language.
    fn found_rows(&self, changed: u64, tag: Option<&str>) -> u64 {
        let number = |tag: &str| {
            let digits = tag.split(|c: char| !c.is_ascii_digit());
            digits
                .into_iter()
                .find(|part| !part.is_empty())?
                .parse()
                .ok()
        };
        tag.and_then(number).unwrap_or(changed)
    }

    /// `(?i)` works on both servers, whatever the collation.
    fn matches_regex(&self, text: &str, regex: &str) -> String {
        format!(
            "{text} regexp {}",
            self.quote_literal(&format!("(?i){regex}"))
        )
    }

    fn shortened(
        &self,
        column: &str,
        type_name: &str,
        category: TypeCategory,
        limit: usize,
    ) -> Option<Shortened> {
        let (base, rest) = base_type(type_name);
        let is_long = match base.as_str() {
            "text" | "mediumtext" | "longtext" | "blob" | "mediumblob" | "longblob" | "vector" => {
                true
            }
            "json" => true,
            // Up to four bytes for each character.
            "varchar" | "varbinary" => length(rest).is_none_or(|length| length * 4 > limit),
            _ => category == TypeCategory::Geometry,
        };
        if !is_long {
            return None;
        }
        let is_cut = format!("coalesce(octet_length({column}) > {limit}, false)");
        let (start, whole) = match is_bytes(&base) {
            true => {
                let start = format!("substring({column}, 1, {SHOWN_WHEN_CUT})");
                (
                    self.printed(&start, type_name),
                    self.printed(column, type_name),
                )
            }
            false => (
                format!("left({column}, {SHOWN_WHEN_CUT})"),
                column.to_owned(),
            ),
        };
        Some(Shortened {
            value: format!("case when {is_cut} then {start} else {whole} end"),
            is_cut,
        })
    }

    fn sorted_by_index(&self, index: &str) -> Option<String> {
        // The server uses this one anyway, and MySQL not if it is told to.
        if index == "PRIMARY" {
            return None;
        }
        let index = self.quote_identifier(index);
        Some(format!("\nforce index for order by ({index})"))
    }

    /// Without strict mode the server cuts what doesn't fit. By default it also
    /// waits for a lock on a table for a year.
    fn prepare_saving(&self) -> Option<&'static str> {
        Some(
            "set @otterbase_sql_mode = @@session.sql_mode, \
             @otterbase_row_wait = @@session.innodb_lock_wait_timeout, \
             @otterbase_table_wait = @@session.lock_wait_timeout, \
             session sql_mode = concat(@@session.sql_mode, ',STRICT_ALL_TABLES'), \
             session innodb_lock_wait_timeout = \
             cast(least(@@session.innodb_lock_wait_timeout, 10) as signed), \
             session lock_wait_timeout = cast(least(@@session.lock_wait_timeout, 10) as signed)",
        )
    }

    fn finish_saving(&self) -> Option<&'static str> {
        Some(
            "set session sql_mode = @otterbase_sql_mode, \
             session innodb_lock_wait_timeout = @otterbase_row_wait, \
             session lock_wait_timeout = @otterbase_table_wait, \
             @otterbase_sql_mode = null, @otterbase_row_wait = null, \
             @otterbase_table_wait = null",
        )
    }

    fn text_settings(&self) -> Option<&'static str> {
        Some(
            "select @@session.time_zone, @@session.character_set_client, \
             @@session.character_set_connection, @@session.character_set_results, \
             find_in_set('PAD_CHAR_TO_FULL_LENGTH', @@session.sql_mode) > 0",
        )
    }

    fn rows(&self) -> Option<&'static dyn RowDialect> {
        Some(&MySqlRows)
    }

    fn ddl(&self) -> Option<&'static dyn DdlWriter> {
        Some(&MYSQL)
    }

    fn ddl_for(&self, server: &ServerInfo) -> Option<&'static dyn DdlWriter> {
        Some(match server.version.contains("MariaDB") {
            true => &MARIADB,
            false => &MYSQL,
        })
    }

    fn is_same_ddl(&self, a: &ServerInfo, b: &ServerInfo) -> bool {
        let [a, b] = [a, b].map(|server| server.version.contains("MariaDB"));
        a == b
    }

    fn role(&self, name: &str) -> String {
        account(name)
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

    fn default_search_path_query(&self) -> Option<&'static str> {
        self.search_path_query()
    }

    fn grammar(&self, server: Option<&ServerInfo>) -> Option<&'static Grammar> {
        Some(grammar::of(server))
    }

    /// A list of names could be cut, so its length is set for this query.
    /// MariaDB takes that for a comment, and has room for more.
    fn names_query(&self, names: &[&str]) -> Option<String> {
        let names: Vec<_> = names.iter().map(|name| self.quote_literal(name)).collect();
        let names = names.join(", ");
        Some(format!(
            "\
select /*+ set_var(group_concat_max_len = 1000000) */ 'schema', schema_name, '', ''
from information_schema.schemata where schema_name in ({names})
union all
select 'relation', c.table_schema, c.table_name,
    group_concat(c.column_name order by c.ordinal_position separator ',')
from information_schema.columns c
where c.table_name in ({names})
group by c.table_schema, c.table_name
union all
select 'routine', routine_schema, routine_name, ''
from information_schema.routines where routine_name in ({names})"
        ))
    }

    fn look_in(&self, path: &[String]) -> Option<String> {
        let [database] = path else { return None };
        Some(format!("use {}", self.quote_identifier(database)))
    }

    /// By default a session waits a year for a table that is being changed.
    fn examining_settings(&self) -> Option<&'static str> {
        Some("set session lock_wait_timeout = 1")
    }

    fn certain_mistake(&self, error: &QueryError) -> Option<String> {
        let (_, message) = error.message.split_once("): ")?;
        match error.code.as_deref()? {
            // It goes on about the manual before it quotes what follows.
            "1064" | "1149" => Some(match message.split_once("near '") {
                Some((_, rest)) if !rest.starts_with('\'') => "Syntax error.".into(),
                Some(_) => "Syntax error: the statement isn't complete.".into(),
                None => message.to_owned(),
            }),
            // Functions: unknown, with the wrong number or kind of values, or
            // where they can't be.
            "1111" | "1210" | "1305" | "1582" | "1583" | "1584" | "1630" | "3593" | "4015"
            | "4078" | "4079" => Some(message.to_owned()),
            _ => None,
        }
    }

    /// What doesn't fit are only warnings then, which
    /// [`copy_in`](crate::DriverConnection::copy_in) makes errors of.
    fn bulk_load(&self, table: &str, columns: &[String]) -> Option<String> {
        Some(format!(
            "load data local infile 'rows' into table {table} character set utf8mb4 \
             fields terminated by '\\t' escaped by '\\\\' lines terminated by '\\n' ({})",
            columns.join(", ")
        ))
    }

    fn bulk_takes(&self, type_name: &str) -> bool {
        const PLAIN: [&str; 25] = [
            "tinyint",
            "smallint",
            "mediumint",
            "int",
            "integer",
            "bigint",
            "decimal",
            "numeric",
            "float",
            "double",
            "year",
            "date",
            "datetime",
            "time",
            "char",
            "varchar",
            "tinytext",
            "text",
            "mediumtext",
            "longtext",
            "enum",
            "set",
            "json",
            "bool",
            "boolean",
        ];
        PLAIN.contains(&base_type(type_name).0.as_str())
    }

    fn refuses_bulk(&self, error: &QueryError) -> bool {
        // Either side can switch it off, and the servers have different numbers.
        matches!(
            error.code.as_deref(),
            Some("1148" | "2068" | "3948" | "3950" | "4166")
        )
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
            for byte in value.bytes() {
                match byte {
                    b'\\' => out.extend_from_slice(b"\\\\"),
                    b'\t' => out.extend_from_slice(b"\\t"),
                    b'\n' => out.extend_from_slice(b"\\n"),
                    0 => out.extend_from_slice(b"\\0"),
                    byte => out.push(byte),
                }
            }
        }
        out.push(b'\n');
    }

    fn insert_ending(&self, on_conflict: &OnConflict, columns: &[String]) -> Option<String> {
        let key = match on_conflict {
            OnConflict::Fail => return Some(String::new()),
            // `INSERT IGNORE` would also take values that don't fit.
            OnConflict::Skip => columns,
            OnConflict::Update(key) => key,
        };
        let changed = columns.iter().filter(|name| !key.contains(name));
        let mut set: Vec<_> = changed
            .map(|name| format!("{name} = values({name})"))
            .collect();
        if set.is_empty() {
            let first = columns.first()?;
            set.push(format!("{first} = {first}"));
        }
        Some(format!(" on duplicate key update {}", set.join(", ")))
    }

    fn prepare_loading(&self) -> Option<&'static str> {
        Some(
            "set session sql_mode = \
             concat(@@session.sql_mode, ',STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO')",
        )
    }

    /// `TRUNCATE` would commit.
    fn clear_table(&self, table: &str) -> String {
        format!("delete from {table}")
    }

    fn row_of(&self, error: &QueryError) -> Option<(u64, String)> {
        let (message, row) = error.message.rsplit_once(" at row ")?;
        Some((row.parse().ok()?, message.to_owned()))
    }

    fn is_row_error(&self, error: &QueryError) -> bool {
        let code = error.code.as_deref().and_then(|code| code.parse().ok());
        matches!(
            code,
            Some(
                // Missing, too large, or of another type.
                1048 | 1261 | 1262 | 1263 | 1264 | 1265 | 1292 | 1364 | 1365 | 1366 | 1367 | 1406 | 1411 | 1416
                    | 1441 | 1525 | 1690 | 3140 | 3141 | 3156 | 3157 | 3854
                    // There already, or without what it refers to.
                    | 1062 | 1169 | 1216 | 1217 | 1451 | 1452 | 1557 | 1586 | 1761 | 1762
                    // Refused by a check, a view, a trigger, or the partitions.
                    | 1369 | 1526 | 1644 | 1748 | 3819 | 4025
            )
        )
    }

    fn key_type_for(&self, kind: ValueKind) -> &'static str {
        match kind {
            // Longer ones can't be in a key.
            ValueKind::Text => "varchar(255)",
            kind => self.type_for(kind),
        }
    }

    fn type_for(&self, kind: ValueKind) -> &'static str {
        match kind {
            ValueKind::Boolean => "boolean",
            ValueKind::Integer => "int",
            ValueKind::BigInteger => "bigint",
            ValueKind::Decimal => "decimal(38, 10)",
            ValueKind::Float => "double",
            ValueKind::Date => "date",
            ValueKind::Time => "time(6)",
            // A `timestamp` ends in 2038.
            ValueKind::DateTime | ValueKind::DateTimeZone => "datetime(6)",
            ValueKind::Uuid => "char(36)",
            ValueKind::Json => "json",
            ValueKind::Text => "text",
        }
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
                    let is_function = functions::is_harmless(&name);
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
pub(super) const WORDS_BEFORE_PARENTHESIS: &[&str] = &[
    "all", "and", "any", "as", "between", "binary", "by", "case", "char", "decimal", "distinct",
    "div", "else", "except", "exists", "from", "having", "in", "index", "intersect", "is", "join",
    "key", "like", "limit", "mod", "not", "offset", "on", "or", "over", "partition",
    "regexp", "rlike", "select", "some", "straight_join", "then", "union", "using", "values", "when",
    "where", "xor",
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
pub(super) fn unquoted(text: &str) -> String {
    let inner = text.strip_prefix('`').unwrap_or(text);
    let inner = inner.strip_suffix('`').unwrap_or(inner);
    inner.replace("``", "`")
}

/// The words of a statement, lower case, with everything else as `""`.
/// Quoted names are included without their quotes.
pub(super) struct Words {
    words: Vec<String>,
    /// How many parentheses are open around each word.
    depths: Vec<usize>,
    /// The word in no parentheses that changes rows.
    change: Option<usize>,
    /// Holds a `/*! … */`.
    pub runs_comments: bool,
    /// Sets a variable on the way, with `:=`.
    pub assigns: bool,
}

/// Words that mean something else when they are quoted.
const NEVER_NAMES: [&str; 5] = ["where", "limit", "drop", "update", "delete"];

impl Words {
    pub fn of(statement: &str) -> Self {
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

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn at(&self, ix: usize) -> &str {
        self.words.get(ix).map_or("", String::as_str)
    }

    fn has(&self, word: &str) -> bool {
        self.words.iter().any(|other| other == word)
    }

    fn has_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.has(word))
    }

    pub fn has_sequence(&self, sequence: &[&str]) -> bool {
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
