//! Definitions of parts of a table that were made here rather than read, and
//! what can be told from a statement that somebody wrote.

use std::ops::Range;

use super::{bare, qualified, quoted};
use crate::{
    catalog::*,
    ddl::{Argument, ArgumentMode, RoutineHeader},
    dialect::{Token, TokenKind, tokens},
    mysql::{dialect::RULES, introspect::comment_clause},
};

pub(super) fn foreign_key(key: &ForeignKey) -> String {
    let list = |names: &[String]| {
        let names: Vec<_> = names.iter().map(|name| quoted(name)).collect();
        names.join(", ")
    };
    let mut sql = format!(
        "FOREIGN KEY ({}) REFERENCES {} ({})",
        list(&key.columns),
        qualified(&key.references),
        list(&key.referenced_columns)
    );
    for (event, action) in [("DELETE", key.on_delete), ("UPDATE", key.on_update)] {
        let action = match action {
            ForeignKeyAction::NoAction => continue,
            ForeignKeyAction::Restrict => "RESTRICT",
            ForeignKeyAction::Cascade => "CASCADE",
            ForeignKeyAction::SetNull => "SET NULL",
            ForeignKeyAction::SetDefault => "SET DEFAULT",
        };
        sql += &format!(" ON {event} {action}");
    }
    sql
}

pub(super) fn constraint(constraint: &Constraint) -> String {
    let columns: Vec<_> = constraint.columns.iter().map(|name| quoted(name)).collect();
    let columns = columns.join(", ");
    match constraint.kind {
        ConstraintKind::PrimaryKey => format!("PRIMARY KEY ({columns})"),
        ConstraintKind::Unique => format!("UNIQUE KEY {} ({columns})", quoted(&constraint.name)),
        ConstraintKind::Check | ConstraintKind::Exclusion => constraint.definition.clone(),
    }
}

/// As the catalog has it for an index of the server.
pub(super) fn index(table: &ObjectName, index: &Index, is_maria: bool) -> String {
    let keys: Vec<_> = index.keys.iter().map(index_key).collect();
    let keys = keys.join(", ");
    let table = qualified(table);
    let name = match index.name.is_empty() {
        true => String::new(),
        false => format!("{} ", quoted(&index.name)),
    };
    let mut sql = match index.method.as_str() {
        _ if index.primary => format!("ALTER TABLE {table} ADD PRIMARY KEY ({keys})"),
        method @ ("fulltext" | "spatial" | "vector") => {
            let method = method.to_uppercase();
            format!("CREATE {method} INDEX {name}ON {table} ({keys})")
        }
        method => {
            let kind = if index.unique { "UNIQUE " } else { "" };
            let method = if method == "hash" { "HASH" } else { "BTREE" };
            format!("CREATE {kind}INDEX {name}ON {table} ({keys}) USING {method}")
        }
    };
    if !index.valid && !index.primary {
        sql += if is_maria { " IGNORED" } else { " INVISIBLE" };
    }
    sql.extend(index.comment.as_deref().map(comment_clause));
    sql
}

pub(super) fn index_key(key: &IndexKey) -> String {
    let order = if key.descending { " DESC" } else { "" };
    format!("{}{order}", key.expression)
}

/// Reads `name(10) desc, (lower(note))`.
pub(super) fn index_keys(sql: &str) -> Vec<IndexKey> {
    let tokens: Vec<Token> = plain(sql).collect();
    let mut keys = Vec::new();
    let (mut depth, mut first) = (0, 0);
    for at in 0..=tokens.len() {
        match tokens.get(at).map(|token| &sql[token.range.clone()]) {
            Some("(") => depth += 1,
            Some(")") => depth -= 1,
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
    let text = |token: &Token| &sql[token.range.clone()];
    let is = |token: &Token, word: &str| text(token).eq_ignore_ascii_case(word);
    let mut key = IndexKey::default();
    if let [rest @ .., last] = tokens
        && (is(last, "desc") || is(last, "asc"))
        && !rest.is_empty()
    {
        key.descending = is(last, "desc");
        tokens = rest;
    }
    let (first, last) = (tokens.first()?, tokens.last()?);
    let written = &sql[first.range.start..last.range.end];
    key.expression = match tokens {
        [name] if is_name(name) => quoted(&bare(text(name))),
        // Only the first characters.
        [name, open, length, close]
            if is_name(name)
                && text(open) == "("
                && length.kind == TokenKind::Number
                && text(close) == ")" =>
        {
            format!("{}({})", quoted(&bare(text(name))), text(length))
        }
        // An expression needs parentheses of its own.
        _ if closes_at_end(sql, tokens) => written.to_owned(),
        _ => format!("({written})"),
    };
    Some(key)
}

/// Whether one pair of parentheses is around all of it.
fn closes_at_end(sql: &str, tokens: &[Token]) -> bool {
    let mut depth = 0;
    for (at, token) in tokens.iter().enumerate() {
        match &sql[token.range.clone()] {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return at > 0 && at + 1 == tokens.len();
        }
    }
    false
}

/// The column that a part of an index consists of, also if it only takes the
/// first characters.
pub(super) fn plain_name(sql: &str) -> Option<String> {
    let keys = index_keys(sql);
    let [key] = keys.as_slice() else {
        return None;
    };
    let first = plain(&key.expression).next()?;
    is_name(&first).then(|| bare(&key.expression[first.range]))
}

fn plain(sql: &str) -> impl Iterator<Item = Token> {
    tokens(sql, &RULES).filter(|token| token.kind != TokenKind::Comment)
}

fn is_name(token: &Token) -> bool {
    matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
}

/// Words for the same type.
const ALIASES: [(&str, &str); 19] = [
    ("integer", "int"),
    ("int4", "int"),
    ("int1", "tinyint"),
    ("int2", "smallint"),
    ("int3", "mediumint"),
    ("middleint", "mediumint"),
    ("int8", "bigint"),
    ("dec", "decimal"),
    ("numeric", "decimal"),
    ("fixed", "decimal"),
    ("real", "double"),
    ("double precision", "double"),
    ("float8", "double"),
    ("float4", "float"),
    ("character", "char"),
    ("character varying", "varchar"),
    ("char varying", "varchar"),
    ("long varchar", "mediumtext"),
    ("long", "mediumtext"),
];

/// `INTEGER` and `int(11)` both as `int`, `bool` as `tinyint(1)`.
pub(super) fn canonical_type(name: &str, is_maria: bool) -> String {
    let all: Vec<Token> = plain(name).collect();
    let text = |token: &Token| &name[token.range.clone()];
    let open = all.iter().position(|token| text(token) == "(");
    // The words before the length, or up to `unsigned` and the like.
    let is_rest = |token: &Token| {
        let rest = ["unsigned", "signed", "zerofill", "character", "charset"];
        rest.contains(&text(token).to_ascii_lowercase().as_str()) && token.range.start > 0
    };
    let ends = open.unwrap_or(all.len());
    let ends = all[..ends].iter().position(is_rest).unwrap_or(ends);
    let words: Vec<_> = all[..ends]
        .iter()
        .map(|token| text(token).to_ascii_lowercase())
        .collect();
    let mut base = words.join(" ");
    if let Some((_, real)) = ALIASES.iter().find(|(alias, _)| *alias == base) {
        base = (*real).to_owned();
    }
    let mut at = ends;
    let mut arguments = String::new();
    if all.get(at).is_some_and(|token| text(token) == "(") {
        let mut depth = 0;
        while let Some(token) = all.get(at) {
            match text(token) {
                "(" => depth += 1,
                ")" => depth -= 1,
                _ => {}
            }
            arguments += text(token);
            at += 1;
            if depth == 0 {
                break;
            }
        }
    }
    let rest: Vec<_> = all[at..]
        .iter()
        .map(|token| text(token).to_ascii_lowercase())
        .filter(|word| word != "signed")
        .collect();
    let has = |word: &str| rest.iter().any(|other| other == word);
    match base.as_str() {
        "bool" | "boolean" => (base, arguments) = ("tinyint".into(), "(1)".into()),
        "serial" => return "bigint unsigned".into(),
        "json" | "longtext" if is_maria => {}
        "decimal" => {
            let digits = arguments.trim_matches(['(', ')']).to_owned();
            arguments = match digits.split_once(',') {
                Some(_) => arguments,
                None if digits.is_empty() => "(10,0)".into(),
                None => format!("({digits},0)"),
            };
        }
        "char" | "binary" | "bit" if arguments.is_empty() => arguments = "(1)".into(),
        "year" => arguments.clear(),
        "datetime" | "timestamp" | "time" if arguments == "(0)" => arguments.clear(),
        // How wide a number is shown says nothing about it, but these do.
        "tinyint" if arguments == "(1)" && !has("unsigned") => {}
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" if !has("zerofill") => {
            arguments.clear();
        }
        _ => {}
    }
    let mut sql = base + &arguments;
    for word in rest {
        sql.push(' ');
        sql += &word;
    }
    sql
}

/// What the first words of a statement say that creates a view, routine,
/// trigger, or event.
#[derive(Debug, Clone)]
pub(super) struct Header {
    pub kind: ObjectKind,
    /// The schema is empty if it isn't written.
    pub name: ObjectName,
    pub name_range: Range<usize>,
    /// The table of a trigger, and where its name stands.
    pub table: Option<(ObjectName, Range<usize>)>,
    /// Behind `CREATE`.
    pub after_create: usize,
    pub or_replace: bool,
    /// The whole `DEFINER=…`.
    pub definer: Option<Range<usize>>,
    /// Where `DEFINER=…` goes if it isn't there.
    pub definer_at: usize,
    pub if_not_exists: Option<Range<usize>>,
    /// Behind the name, or behind `FOR EACH ROW` of a trigger.
    pub rest_at: usize,
    /// The whole `FOLLOWS …` or `PRECEDES …` of a trigger.
    pub order: Option<Range<usize>>,
}

struct Words<'a> {
    sql: &'a str,
    tokens: Vec<Token>,
}

impl Words<'_> {
    fn text(&self, ix: usize) -> &str {
        let token = self.tokens.get(ix);
        token.map_or("", |token| &self.sql[token.range.clone()])
    }

    fn is(&self, ix: usize, word: &str) -> bool {
        self.text(ix).eq_ignore_ascii_case(word)
    }

    fn end(&self, ix: usize) -> usize {
        self.tokens
            .get(ix)
            .map_or(self.sql.len(), |token| token.range.end)
    }

    /// A name with or without its schema, where it stands, and what follows.
    fn name(&self, at: usize) -> Option<(ObjectName, Range<usize>, usize)> {
        let first = self.tokens.get(at).filter(|token| is_name(token))?;
        let own = bare(self.text(at));
        if self.text(at + 1) != "." {
            return Some((ObjectName::new("", own), first.range.clone(), at + 1));
        }
        let second = self.tokens.get(at + 2).filter(|token| is_name(token))?;
        let name = ObjectName::new(own, bare(self.text(at + 2)));
        Some((name, first.range.start..second.range.end, at + 3))
    }
}

pub(super) fn header(sql: &str) -> Option<Header> {
    let words = Words {
        sql,
        tokens: plain(sql).collect(),
    };
    if !words.is(0, "create") {
        return None;
    }
    let or_replace = words.is(1, "or") && words.is(2, "replace");
    let mut at = if or_replace { 3 } else { 1 };
    if words.is(at, "algorithm") {
        at += 3;
    }
    let definer_at = words.tokens.get(at)?.range.start;
    let mut definer = None;
    if words.is(at, "definer") {
        let start = at;
        // `=` and the name
        at += 3;
        if words.text(at) == "@" {
            at += 2;
        } else if words.text(at).starts_with('@') {
            at += 1;
        }
        if words.text(at) == "(" {
            at += 2;
        }
        definer = Some(words.tokens[start].range.start..words.end(at - 1));
    }
    if words.is(at, "sql") && words.is(at + 1, "security") {
        at += 3;
    }
    if words.is(at, "aggregate") {
        at += 1;
    }
    let kind = match words.text(at).to_ascii_lowercase().as_str() {
        "view" => ObjectKind::Relation(RelationKind::View),
        "function" => ObjectKind::Routine(RoutineKind::Function),
        "procedure" => ObjectKind::Routine(RoutineKind::Procedure),
        "trigger" => ObjectKind::Trigger,
        "event" => ObjectKind::Event,
        _ => return None,
    };
    at += 1;
    let mut if_not_exists = None;
    if words.is(at, "if") && words.is(at + 1, "not") && words.is(at + 2, "exists") {
        if_not_exists = Some(words.tokens[at].range.start..words.end(at + 2));
        at += 3;
    }
    let (name, name_range, next) = words.name(at)?;
    let (mut table, mut order, mut rest_at) = (None, None, name_range.end);
    if kind == ObjectKind::Trigger {
        // MariaDB takes several events: `insert or update of a, b`.
        let on = (next..words.tokens.len()).find(|ix| words.is(*ix, "on"))?;
        let (target, range, mut next) = words.name(on + 1)?;
        table = Some((target, range));
        if words.is(next, "for") && words.is(next + 1, "each") && words.is(next + 2, "row") {
            next += 3;
        }
        rest_at = words.end(next - 1);
        if (words.is(next, "follows") || words.is(next, "precedes"))
            && let Some((_, range, _)) = words.name(next + 1)
        {
            order = Some(words.tokens[next].range.start..range.end);
        }
    }
    Some(Header {
        kind,
        name,
        name_range,
        table,
        after_create: words.tokens[0].range.end,
        or_replace,
        definer,
        definer_at,
        if_not_exists,
        rest_at,
        order,
    })
}

/// Reads `CREATE PROCEDURE name(arguments)`.
pub(super) fn routine_header(sql: &str) -> Option<RoutineHeader> {
    let header = header(sql)?;
    let ObjectKind::Routine(kind) = header.kind else {
        return None;
    };
    let rest = &sql[header.rest_at..];
    let tokens: Vec<Token> = plain(rest).collect();
    let text = |ix: usize| {
        tokens
            .get(ix)
            .map_or("", |token| &rest[token.range.clone()])
    };
    if text(0) != "(" {
        return None;
    }
    let mut arguments = Vec::new();
    let (mut depth, mut first, mut closed) = (0, 1, false);
    for at in 1..tokens.len() {
        let ends = depth == 0 && matches!(text(at), "," | ")");
        if ends && at > first {
            arguments.push(argument(rest, &tokens[first..at])?);
        }
        match text(at) {
            ")" if depth == 0 => {
                closed = true;
                break;
            }
            "," if depth == 0 => first = at + 1,
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
    }
    closed.then_some(RoutineHeader {
        name: header.name,
        name_range: header.name_range,
        is_procedure: kind == RoutineKind::Procedure,
        or_replace: header.or_replace,
        arguments,
    })
}

fn argument(sql: &str, tokens: &[Token]) -> Option<Argument> {
    let text = |ix: usize| tokens.get(ix).map_or("", |token| &sql[token.range.clone()]);
    let mode = match text(0).to_ascii_lowercase().as_str() {
        // It can also be a name, with a type behind it.
        _ if tokens.len() < 3 => None,
        "in" => Some(ArgumentMode::In),
        "out" => Some(ArgumentMode::Out),
        "inout" => Some(ArgumentMode::InOut),
        _ => None,
    };
    let at = usize::from(mode.is_some());
    let start = tokens.get(at + 1)?.range.start;
    Some(Argument {
        mode: mode.unwrap_or_default(),
        name: Some(bare(text(at))),
        type_name: sql[start..tokens.last()?.range.end].to_owned(),
        default: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_an_index_is_sorted_by() {
        let keys = index_keys("a, `b c`(10) desc, lower(d), (e + 1) asc, (a) + (b), `in``x`,");
        let written: Vec<_> = keys.iter().map(index_key).collect();
        assert_eq!(
            written,
            [
                "`a`",
                "`b c`(10) DESC",
                "(lower(d))",
                "(e + 1)",
                "((a) + (b))",
                "`in``x`"
            ]
        );
        assert_eq!(plain_name("`b c`(10) desc").as_deref(), Some("b c"));
        assert_eq!(plain_name("a").as_deref(), Some("a"));
        assert_eq!(plain_name("lower(a)"), None);
        assert_eq!(plain_name("a, b"), None);
    }

    #[test]
    fn types_have_one_name() {
        for (typed, real) in [
            ("INTEGER", "int"),
            ("int(11)", "int"),
            ("int(10) unsigned", "int unsigned"),
            ("INT UNSIGNED ZEROFILL", "int unsigned zerofill"),
            ("int(5) unsigned zerofill", "int(5) unsigned zerofill"),
            ("tinyint(1)", "tinyint(1)"),
            ("tinyint(4)", "tinyint"),
            ("Bool", "tinyint(1)"),
            ("numeric(10, 2)", "decimal(10,2)"),
            ("decimal(5)", "decimal(5,0)"),
            ("decimal", "decimal(10,0)"),
            ("char", "char(1)"),
            ("character varying (20)", "varchar(20)"),
            ("double precision", "double"),
            ("ENUM('A', 'b c')", "enum('A','b c')"),
            ("datetime(0)", "datetime"),
            ("datetime(6)", "datetime(6)"),
            ("year(4)", "year"),
            ("bigint signed", "bigint"),
        ] {
            assert_eq!(canonical_type(typed, false), real, "{typed}");
            assert_eq!(canonical_type(real, false), real, "{real}");
        }
    }

    #[test]
    fn headers() {
        let sql = "create or replace algorithm = merge definer = 'a b'@'%' sql security invoker \
                   view s.`v``1` (x) as select 1";
        let header = header(sql).unwrap();
        assert_eq!(header.name, ObjectName::new("s", "v`1"));
        assert_eq!(&sql[header.definer.unwrap()], "definer = 'a b'@'%'");
        assert!(header.or_replace);

        for definer in ["root@localhost", "current_user", "current_user()", "`x`"] {
            let sql = format!("create definer={definer} event if not exists e on schedule");
            let header = super::header(&sql).unwrap();
            assert_eq!(header.kind, ObjectKind::Event, "{definer}");
            assert_eq!(&sql[header.definer.unwrap()], format!("definer={definer}"));
            assert_eq!(&sql[header.if_not_exists.unwrap()], "if not exists");
            assert_eq!(header.name.name, "e");
        }

        let sql = "CREATE TRIGGER t BEFORE INSERT ON s.`on` FOR EACH ROW follows `other` begin end";
        let header = super::header(sql).unwrap();
        assert_eq!(header.table.unwrap().0, ObjectName::new("s", "on"));
        assert_eq!(&sql[header.order.unwrap()], "follows `other`");
        assert!(sql[header.rest_at..].starts_with(" follows"));

        for wrong in ["create table t (a int)", "select 1", "create view", ""] {
            assert!(super::header(wrong).is_none(), "{wrong}");
        }
    }

    #[test]
    fn arguments_of_routines() {
        let sql =
            "create procedure s.p(in a int, INOUT `b c` decimal(10, 2), out varchar(5), d int)";
        let header = routine_header(sql).unwrap();
        assert!(header.is_procedure);
        let shown: Vec<_> = header
            .arguments
            .iter()
            .map(|a| (a.mode, a.name.as_deref().unwrap(), a.type_name.as_str()))
            .collect();
        assert_eq!(
            shown[..2],
            [
                (ArgumentMode::In, "a", "int"),
                (ArgumentMode::InOut, "b c", "decimal(10, 2)"),
            ]
        );
        assert_eq!(shown[3], (ArgumentMode::In, "d", "int"));
        assert!(routine_header("create function f() returns int return 1").is_some());
        assert!(routine_header("create function f(a int").is_none());
        assert!(routine_header("create view v as select 1").is_none());
    }
}
