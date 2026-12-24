//! Definitions of parts of a table that were made here rather than read, and
//! what can be told from the text of a routine.

use super::{id, ids, qualified, wrapped};
use crate::{
    catalog::*,
    ddl::{Argument, ArgumentMode, RoutineHeader, TextHeader},
    dialect::{Dialect as _, Token, TokenKind, tokens},
    postgres::PostgresDialect,
};

pub(super) fn foreign_key(key: &ForeignKey) -> String {
    let mut sql = format!(
        "FOREIGN KEY ({}) REFERENCES {}",
        ids(&key.columns),
        qualified(&key.references)
    );
    if !key.referenced_columns.is_empty() {
        sql += &format!("({})", ids(&key.referenced_columns));
    }
    for (event, action) in [("UPDATE", key.on_update), ("DELETE", key.on_delete)] {
        let action = match action {
            ForeignKeyAction::NoAction => continue,
            ForeignKeyAction::Restrict => "RESTRICT",
            ForeignKeyAction::Cascade => "CASCADE",
            ForeignKeyAction::SetNull => "SET NULL",
            ForeignKeyAction::SetDefault => "SET DEFAULT",
        };
        sql += &format!(" ON {event} {action}");
    }
    sql + deferral(key.deferrable, key.initially_deferred)
        + if key.validated { "" } else { " NOT VALID" }
}

fn deferral(deferrable: bool, deferred: bool) -> &'static str {
    match (deferrable, deferred) {
        (_, true) => " DEFERRABLE INITIALLY DEFERRED",
        (true, false) => " DEFERRABLE",
        (false, false) => "",
    }
}

pub(super) fn constraint(constraint: &Constraint) -> String {
    let word = match constraint.kind {
        ConstraintKind::PrimaryKey => "PRIMARY KEY",
        ConstraintKind::Unique => "UNIQUE",
        ConstraintKind::Check | ConstraintKind::Exclusion => {
            return constraint.definition.clone();
        }
    };
    let deferral = deferral(constraint.deferrable, constraint.initially_deferred);
    format!("{word} ({}){deferral}", ids(&constraint.columns))
}

pub(super) fn index(table: &ObjectName, index: &Index) -> String {
    let unique = if index.unique { "UNIQUE " } else { "" };
    let name = match index.name.is_empty() {
        true => String::new(),
        false => format!("{} ", id(&index.name)),
    };
    let sorted = matches!(index.method.as_str(), "" | "btree");
    let keys = index.keys.iter().map(|key| index_key(key, sorted));
    let mut sql = format!(
        "CREATE {unique}INDEX {name}ON {} USING {} ({})",
        qualified(table),
        match index.method.as_str() {
            "" => "btree".to_owned(),
            method => id(method),
        },
        keys.collect::<Vec<_>>().join(", ")
    );
    if !index.included.is_empty() {
        sql += &format!(" INCLUDE ({})", ids(&index.included));
    }
    if index.nulls_not_distinct {
        sql += " NULLS NOT DISTINCT";
    }
    if !index.options.is_empty() {
        sql += &format!(" WITH ({})", super::parameters(&index.options));
    }
    if let Some(predicate) = &index.predicate {
        sql += &format!(" WHERE {}", wrapped(predicate));
    }
    sql
}

/// `sorted` says whether the index knows an order.
pub(super) fn index_key(key: &IndexKey, sorted: bool) -> String {
    let mut sql = key.expression.clone();
    if let Some(collation) = &key.collation {
        sql += &format!(" COLLATE {collation}");
    }
    if let Some(class) = &key.operator_class {
        sql += &format!(" {class}");
    }
    if sorted && key.descending {
        sql += " DESC";
    }
    // NULLs come first by themselves if the order is descending.
    if sorted && key.nulls_first != key.descending {
        sql += if key.nulls_first {
            " NULLS FIRST"
        } else {
            " NULLS LAST"
        };
    }
    sql
}

pub(super) fn plain_name(sql: &str) -> Option<String> {
    let mut words = tokens(sql, PostgresDialect.lex_rules());
    let word = words.next()?;
    let is_name = matches!(word.kind, TokenKind::Word | TokenKind::QuotedIdentifier);
    (is_name && words.next().is_none()).then(|| name_of_token(&sql[word.range]))
}

pub(super) fn read_name(sql: &str) -> Option<ObjectName> {
    let tokens: Vec<Token> = tokens(sql, PostgresDialect.lex_rules()).collect();
    let name = |token: &Token| {
        let is_name = matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier);
        is_name.then(|| name_of_token(&sql[token.range.clone()]))
    };
    let is_dot = |token: &Token| &sql[token.range.clone()] == ".";
    match tokens.as_slice() {
        [own] => Some(ObjectName::new("", name(own)?)),
        [schema, dot, own] if is_dot(dot) => Some(ObjectName::new(name(schema)?, name(own)?)),
        _ => None,
    }
}

/// Reads `lower(note), created DESC NULLS LAST`. Whatever isn't understood
/// stays a part of the expression, for the server to judge.
pub(super) fn index_keys(sql: &str) -> Vec<IndexKey> {
    let tokens: Vec<Token> = tokens(sql, PostgresDialect.lex_rules()).collect();
    let text = |token: &Token| sql[token.range.clone()].to_ascii_lowercase();
    let mut keys = Vec::new();
    let (mut depth, mut first) = (0, 0);
    for at in 0..=tokens.len() {
        let word = tokens.get(at).map(&text);
        match word.as_deref() {
            Some("(" | "[") => depth += 1,
            Some(")" | "]") => depth -= 1,
            Some(",") if depth == 0 => {
                keys.extend(index_key_of(sql, &tokens[first..at]));
                first = at + 1;
            }
            None => keys.extend(index_key_of(sql, &tokens[first..])),
            _ => {}
        }
    }
    keys
}

fn index_key_of(sql: &str, mut tokens: &[Token]) -> Option<IndexKey> {
    let mut key = IndexKey::default();
    let is = |token: &Token, word: &str| sql[token.range.clone()].eq_ignore_ascii_case(word);
    let mut nulls = None;
    if let [rest @ .., a, b] = tokens
        && is(a, "nulls")
        && (is(b, "first") || is(b, "last"))
        && !rest.is_empty()
    {
        nulls = Some(is(b, "first"));
        tokens = rest;
    }
    if let [rest @ .., last] = tokens
        && (is(last, "desc") || is(last, "asc"))
        && !rest.is_empty()
    {
        key.descending = is(last, "desc");
        tokens = rest;
    }
    key.nulls_first = nulls.unwrap_or(key.descending);
    let (first, last) = (tokens.first()?, tokens.last()?);
    // Everything but a name, a function, and what stands in parentheses needs
    // them, unless a collation or operator class follows.
    let mut depth = 0;
    let mut needs = false;
    for (at, token) in tokens.iter().enumerate() {
        match &sql[token.range.clone()] {
            "(" => depth += 1,
            ")" => depth -= 1,
            "." => {}
            _ if depth == 0 && token.kind == TokenKind::Symbol => needs = true,
            _ if depth == 0 && at == 0 => {
                needs = matches!(token.kind, TokenKind::Number | TokenKind::String);
            }
            _ => {}
        }
    }
    let text = &sql[first.range.start..last.range.end];
    key.expression = match needs {
        true => format!("({text})"),
        false => text.to_owned(),
    };
    Some(key)
}

/// The words Postgres reads as one type, and its own name for that.
const ALIASES: [(&str, &str); 26] = [
    ("int", "integer"),
    ("int4", "integer"),
    ("int2", "smallint"),
    ("int8", "bigint"),
    ("float4", "real"),
    ("float8", "double precision"),
    ("float", "double precision"),
    ("bool", "boolean"),
    ("decimal", "numeric"),
    ("dec", "numeric"),
    ("varchar", "character varying"),
    ("char varying", "character varying"),
    ("char", "character"),
    ("bpchar", "character"),
    ("nchar", "character"),
    ("national character", "character"),
    ("national character varying", "character varying"),
    ("varbit", "bit varying"),
    ("timestamp", "timestamp without time zone"),
    ("timestamptz", "timestamp with time zone"),
    ("time", "time without time zone"),
    ("timetz", "time with time zone"),
    ("serial", "integer"),
    ("bigserial", "bigint"),
    ("smallserial", "smallint"),
    ("pg_catalog.int4", "integer"),
];

/// `Int`, `int4` and `integer` all as `integer`, `varchar (50)` as
/// `character varying(50)`.
pub(super) fn canonical_type(name: &str) -> String {
    let rules = PostgresDialect.lex_rules();
    let (mut words, mut modifiers, mut array) = (Vec::new(), String::new(), String::new());
    let mut depth = 0;
    let mut after_dot = false;
    for token in tokens(name, rules).filter(|token| token.kind != TokenKind::Comment) {
        let text = &name[token.range.clone()];
        match text {
            "(" => depth += 1,
            "[" | "]" => {
                array.push_str(text);
                continue;
            }
            _ => {}
        }
        if depth > 0 {
            modifiers.push_str(&text.to_lowercase());
            depth -= i32::from(text == ")");
            continue;
        }
        // The size of an array means nothing.
        if token.kind == TokenKind::Number && array.ends_with('[') {
            continue;
        }
        let text = match token.kind {
            TokenKind::QuotedIdentifier => text.to_owned(),
            _ => text.to_lowercase(),
        };
        if text == "array" {
            array.push_str("[]");
            continue;
        }
        match words.last_mut() {
            Some(last) if text == "." || after_dot => {
                let last: &mut String = last;
                last.push_str(&text);
            }
            _ => words.push(text.clone()),
        }
        after_dot = text == ".";
    }
    // `timestamp(3) with time zone` has its number in the middle.
    let zone = match words.as_slice() {
        [first, rest @ ..] if matches!(first.as_str(), "time" | "timestamp") => {
            match rest.first().map(String::as_str) {
                Some("with") => Some(" with time zone"),
                _ => Some(" without time zone"),
            }
        }
        _ => None,
    };
    let array = if array.is_empty() { "" } else { "[]" };
    if let Some(zone) = zone {
        return format!("{}{modifiers}{zone}{array}", words[0]);
    }
    let mut base = words.join(" ");
    if let Some(short) = base.strip_prefix("pg_catalog.") {
        base = short.to_owned();
    }
    if let Some((_, real)) = ALIASES.iter().find(|(alias, _)| *alias == base) {
        base = (*real).to_owned();
    }
    match base.as_str() {
        "character" | "bit" if modifiers.is_empty() => modifiers = "(1)".into(),
        // A scale of 0 goes without saying.
        "numeric" if !modifiers.is_empty() && !modifiers.contains(',') => {
            modifiers = modifiers.replace(')', ",0)");
        }
        // `timestamptz(3)`
        "timestamp with time zone" | "time with time zone" if !modifiers.is_empty() => {
            let (first, rest) = base.split_once(' ').unwrap_or((&base, ""));
            return format!("{first}{modifiers} {rest}{array}");
        }
        _ => {}
    }
    format!("{base}{modifiers}{array}")
}

/// A name without its quotes, in the case the server keeps it in.
pub(super) fn name_of_token(text: &str) -> String {
    match text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        Some(inner) => inner.replace("\"\"", "\""),
        None => PostgresDialect.fold(text),
    }
}

/// Reads `CREATE [OR REPLACE] FUNCTION name(arguments)`.
pub(super) fn routine_header(sql: &str) -> Option<RoutineHeader> {
    let tokens: Vec<Token> = tokens(sql, PostgresDialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let text = |ix: usize| tokens.get(ix).map_or("", |token| &sql[token.range.clone()]);
    let is = |ix: usize, word: &str| text(ix).eq_ignore_ascii_case(word);
    if !is(0, "create") {
        return None;
    }
    let or_replace = is(1, "or") && is(2, "replace");
    let mut at = if or_replace { 3 } else { 1 };
    let is_procedure = is(at, "procedure");
    if !is_procedure && !is(at, "function") {
        return None;
    }
    at += 1;
    let start = tokens.get(at)?.range.start;
    let mut names = vec![name_of_token(text(at))];
    while text(at + 1) == "." {
        at += 2;
        names.push(name_of_token(text(at)));
    }
    let name_range = start..tokens.get(at)?.range.end;
    let name = names.pop()?;
    let schema = names.pop().unwrap_or_default();
    at += 1;
    if text(at) != "(" {
        return None;
    }
    let (arguments, end) = argument_list(sql, &tokens, at + 1, ArgumentMode::In)?;
    let mut arguments = arguments;
    if is(end, "returns") && is(end + 1, "table") && text(end + 2) == "(" {
        let (columns, _) = argument_list(sql, &tokens, end + 3, ArgumentMode::Table)?;
        arguments.extend(columns);
    }
    Some(RoutineHeader {
        name: ObjectName::new(schema, name),
        name_range,
        is_procedure,
        or_replace,
        arguments,
    })
}

/// Reads `CREATE [OR REPLACE] VIEW name`, and the same for the others that are
/// edited as text.
pub(super) fn text_header(sql: &str) -> Option<TextHeader> {
    let tokens: Vec<Token> = tokens(sql, PostgresDialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let text = |ix: usize| tokens.get(ix).map_or("", |token| &sql[token.range.clone()]);
    let is = |ix: usize, word: &str| text(ix).eq_ignore_ascii_case(word);
    if !is(0, "create") {
        return None;
    }
    let or_replace = is(1, "or") && is(2, "replace");
    let mut at = if or_replace { 3 } else { 1 };
    let replace_at = tokens.get(at)?.range.start;
    let name = |mut at: usize| {
        let mut names = vec![name_of_token(text(at))];
        while text(at + 1) == "." {
            at += 2;
            names.push(name_of_token(text(at)));
        }
        let name = names.pop().unwrap_or_default();
        (
            ObjectName::new(names.pop().unwrap_or_default(), name),
            at + 1,
        )
    };
    while ["temp", "temporary", "recursive", "constraint"]
        .iter()
        .any(|word| is(at, word))
    {
        at += 1;
    }
    let header = |object: ObjectRef| TextHeader {
        object,
        replace_at,
        or_replace,
    };
    if is(at, "function") || is(at, "procedure") {
        let routine = routine_header(sql)?;
        let kind = match routine.is_procedure {
            true => RoutineKind::Procedure,
            false => RoutineKind::Function,
        };
        let types = routine.arguments.iter().filter(|argument| {
            // `OUT` arguments of a procedure have to be given as well.
            routine.is_procedure && argument.mode == ArgumentMode::Out
                || !matches!(argument.mode, ArgumentMode::Out | ArgumentMode::Table)
        });
        let types: Vec<_> = types.map(|argument| argument.type_name.as_str()).collect();
        let object = ObjectRef::new(ObjectKind::Routine(kind), routine.name);
        return Some(header(object.with_detail(types.join(", "))));
    }
    if is(at, "trigger") || is(at, "rule") {
        let kind = match is(at, "rule") {
            true => ObjectKind::Rule,
            false => ObjectKind::Trigger,
        };
        let (own, next) = name(at + 1);
        // The table stands behind `ON` or, for a rule, `TO`.
        let word = if kind == ObjectKind::Rule { "to" } else { "on" };
        let mut after = (next..tokens.len()).filter(|at| is(*at, word));
        let (table, _) = name(after.next()? + 1);
        return Some(header(ObjectRef::new(kind, table).with_detail(own.name)));
    }
    let materialized = is(at, "materialized");
    at += usize::from(materialized);
    if !is(at, "view") {
        return None;
    }
    at += 1;
    if is(at, "if") {
        at += 3;
    }
    tokens.get(at)?;
    let kind = match materialized {
        true => RelationKind::MaterializedView,
        false => RelationKind::View,
    };
    Some(header(ObjectRef::new(
        ObjectKind::Relation(kind),
        name(at).0,
    )))
}

/// Reads up to the closing parenthesis, and says what comes after that.
fn argument_list(
    sql: &str,
    tokens: &[Token],
    start: usize,
    mode: ArgumentMode,
) -> Option<(Vec<Argument>, usize)> {
    let mut arguments = Vec::new();
    let (mut depth, mut first) = (0, start);
    for at in start..tokens.len() {
        let text = &sql[tokens[at].range.clone()];
        let ends = depth == 0 && matches!(text, "," | ")");
        match text {
            _ if ends => {
                if at > first {
                    arguments.push(argument(sql, &tokens[first..at], mode)?);
                }
                if text == ")" {
                    return Some((arguments, at + 1));
                }
                first = at + 1;
            }
            "(" | "[" => depth += 1,
            ")" | "]" => depth -= 1,
            _ => {}
        }
    }
    None
}

fn argument(sql: &str, mut tokens: &[Token], mode: ArgumentMode) -> Option<Argument> {
    let text = |token: &Token| sql[token.range.clone()].to_ascii_lowercase();
    let mut argument = Argument {
        mode,
        ..Argument::default()
    };
    if tokens.len() > 1 {
        let found = match text(&tokens[0]).as_str() {
            "in" if text(&tokens[1]) == "out" => Some((ArgumentMode::InOut, 2)),
            "in" => Some((ArgumentMode::In, 1)),
            "out" => Some((ArgumentMode::Out, 1)),
            "inout" => Some((ArgumentMode::InOut, 1)),
            "variadic" => Some((ArgumentMode::Variadic, 1)),
            _ => None,
        };
        if let Some((mode, words)) = found {
            argument.mode = mode;
            tokens = &tokens[words..];
        }
    }
    let default = tokens
        .iter()
        .position(|token| matches!(text(token).as_str(), "default" | "="));
    if let Some(at) = default {
        let from = tokens.get(at + 1)?.range.start;
        argument.default = Some(sql[from..tokens.last()?.range.end].to_owned());
        tokens = &tokens[..at];
    }
    // A name stands before the type, unless both words are the type.
    let first = tokens.first()?;
    let end = tokens.last()?.range.end;
    let is_name = tokens.len() > 1
        && matches!(first.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
        && matches!(
            tokens[1].kind,
            TokenKind::Word | TokenKind::QuotedIdentifier
        )
        && !matches!(
            (text(first).as_str(), text(&tokens[1]).as_str()),
            ("double", "precision")
                | ("character" | "char" | "bit" | "national", "varying")
                | ("national", "character" | "char")
                | ("time" | "timestamp", "with" | "without")
                | (
                    "interval",
                    "year" | "month" | "day" | "hour" | "minute" | "second"
                )
        );
    let start = match is_name {
        true => {
            argument.name = Some(name_of_token(&sql[first.range.clone()]));
            tokens[1].range.start
        }
        false => first.range.start,
    };
    argument.type_name = sql[start..end].to_owned();
    Some(argument)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_an_index_is_sorted_by() {
        let keys = index_keys(
            "a, lower(b) desc, (c) nulls first, d + 1 DESC NULLS LAST, \"x, y\" text_ops, f(1, 2),",
        );
        let written: Vec<_> = keys.iter().map(|key| index_key(key, true)).collect();
        assert_eq!(
            written,
            [
                "a",
                "lower(b) DESC",
                "(c) NULLS FIRST",
                "(d + 1) DESC NULLS LAST",
                "\"x, y\" text_ops",
                "f(1, 2)"
            ]
        );
        assert_eq!(plain_name(" \"A b\" ").as_deref(), Some("A b"));
        assert_eq!(plain_name("Ab").as_deref(), Some("ab"));
        assert_eq!(plain_name("a.b"), None);
        assert_eq!(read_name("A.\"B c\""), Some(ObjectName::new("a", "B c")));
        assert_eq!(read_name("b"), Some(ObjectName::new("", "b")));
        assert_eq!(read_name("a."), None);
    }

    #[test]
    fn types_have_one_name() {
        for (typed, real) in [
            ("INT", "integer"),
            ("int4[]", "integer[]"),
            ("int[3][]", "integer[]"),
            ("integer array", "integer[]"),
            ("varchar (50)", "character varying(50)"),
            ("char", "character(1)"),
            ("numeric(10 , 2)", "numeric(10,2)"),
            ("decimal(5)", "numeric(5,0)"),
            ("numeric", "numeric"),
            ("timestamptz", "timestamp with time zone"),
            ("timestamptz(3)", "timestamp(3) with time zone"),
            ("timestamp(3) with time zone", "timestamp(3) with time zone"),
            ("Timestamp", "timestamp without time zone"),
            ("double  precision", "double precision"),
            ("shop.\"Mood\"", "shop.\"Mood\""),
            ("Shop . price [ ]", "shop.price[]"),
            ("text", "text"),
            ("\"char\"", "\"char\""),
        ] {
            assert_eq!(canonical_type(typed), real, "{typed}");
            assert_eq!(canonical_type(real), real, "{real}");
        }
    }

    #[test]
    fn headers_of_routines() {
        let sql = "create or replace function shop.\"Add It\"(a int, inout b double precision \
                   default f(1, 2), variadic text[], c numeric(10, 2) = 3) returns int as $$ x $$";
        let header = routine_header(sql).unwrap();
        assert_eq!(header.name, ObjectName::new("shop", "Add It"));
        assert_eq!(&sql[header.name_range.clone()], "shop.\"Add It\"");
        assert!(header.or_replace && !header.is_procedure);
        let shown: Vec<_> = header
            .arguments
            .iter()
            .map(|a| {
                (
                    a.mode,
                    a.name.as_deref().unwrap_or("-"),
                    a.type_name.as_str(),
                    a.default.as_deref().unwrap_or("-"),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                (ArgumentMode::In, "a", "int", "-"),
                (ArgumentMode::InOut, "b", "double precision", "f(1, 2)"),
                (ArgumentMode::Variadic, "-", "text[]", "-"),
                (ArgumentMode::In, "c", "numeric(10, 2)", "3"),
            ]
        );
        let table = routine_header("CREATE FUNCTION f() RETURNS TABLE(a int, \"B\" text) AS ''");
        let table = table.unwrap();
        assert_eq!(table.arguments.len(), 2);
        assert_eq!(table.arguments[1].mode, ArgumentMode::Table);
        assert_eq!(table.arguments[1].name.as_deref(), Some("B"));
        assert!(routine_header("create procedure p()").unwrap().is_procedure);
        assert!(routine_header("create table t (a int)").is_none());
        assert!(routine_header("create function f(a int").is_none());
    }

    #[test]
    fn indexes_and_keys() {
        let table = ObjectName::new("s", "Order");
        let key = |expression: &str| IndexKey {
            expression: expression.into(),
            ..IndexKey::default()
        };
        let mut wanted = Index {
            name: "i".into(),
            unique: true,
            keys: vec![key("a"), key("lower(b)")],
            included: vec!["C".into()],
            predicate: Some("a > 1".into()),
            ..Index::default()
        };
        wanted.keys[0].descending = true;
        wanted.keys[1].nulls_first = true;
        assert_eq!(
            index(&table, &wanted),
            "CREATE UNIQUE INDEX i ON s.\"Order\" USING btree (a DESC NULLS LAST, \
             lower(b) NULLS FIRST) INCLUDE (\"C\") WHERE (a > 1)"
        );
        let key = ForeignKey {
            columns: vec!["a".into()],
            references: table,
            referenced_columns: vec!["id".into()],
            on_delete: ForeignKeyAction::SetNull,
            initially_deferred: true,
            ..ForeignKey::default()
        };
        assert_eq!(
            foreign_key(&key),
            "FOREIGN KEY (a) REFERENCES s.\"Order\"(id) ON DELETE SET NULL \
             DEFERRABLE INITIALLY DEFERRED NOT VALID"
        );
    }
}
