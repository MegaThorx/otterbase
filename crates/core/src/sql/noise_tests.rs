//! SQL as it looks while somebody types it: cut off, with quotes and comments
//! that never end, and with characters of several bytes. Everything that reads
//! it runs on each key, so nothing may panic, take forever, or name a place
//! that isn't in the text.

use std::{
    collections::HashSet,
    ops::Range,
    sync::{Arc, OnceLock},
};

use super::{
    analysis::analyze,
    check::{Known, Touched, check, understands},
    comment::toggle_comment,
    complete::{Request, complete},
    format::{FormatOptions, KeywordCase, format},
    navigate::Script,
    params::{Value, fill, parameters},
};
use crate::{
    catalog::{Catalog, Column, Relation, Routine, RoutineKind, Schema},
    dialect::{Dialect, Token, TokenKind, mentions, redact, risks, split, statement_at, tokens},
    driver,
    noise::{Dice, boundary, each_seed, garble, jumble},
};

const DIALECTS: [&str; 3] = ["postgres", "mysql", "sqlite"];

/// Statements that are valid, for each of [`DIALECTS`].
const VALID: [&[&str]; 3] = [
    &[
        include_str!("../../tests/fixtures/valid.sql"),
        include_str!("../../tests/fixtures/ddl.sql"),
        include_str!("../../tests/fixtures/alter.sql"),
        include_str!("../../tests/fixtures/checks.sql"),
    ],
    &[
        include_str!("../../tests/fixtures/valid_mysql.sql"),
        include_str!("../../tests/fixtures/valid_mariadb.sql"),
        include_str!("../../tests/fixtures/ddl_mysql.sql"),
        include_str!("../../tests/fixtures/script_mysql.sql"),
        include_str!("../../tests/fixtures/alter_mysql.sql"),
    ],
    &[
        include_str!("../../tests/fixtures/valid.sql"),
        include_str!("../../tests/fixtures/alter.sql"),
    ],
];

/// What makes text mean something else from there on.
const PIECES: [&str; 64] = [
    "'",
    "\"",
    "`",
    "''",
    "/*",
    "*/",
    "--",
    "-- ",
    "#",
    "$$",
    "$a$",
    "$1",
    ":name",
    "${x}",
    "(",
    ")",
    "[",
    "]",
    ";",
    ",",
    ".",
    "::",
    "\\",
    "\n",
    "\r\n",
    "é",
    "ß",
    "日本",
    "😀",
    "\0",
    "\u{a0}",
    "e'",
    "E'\\",
    "x'",
    "/*!",
    "/*!50000 ",
    "delimiter //\n",
    "//",
    " begin ",
    " end ",
    " case ",
    " when ",
    "select ",
    " from ",
    " where ",
    "with ",
    " as ",
    " join ",
    " union ",
    "insert into ",
    " values ",
    "@",
    "@@",
    " null ",
    "0x",
    "1e",
    " ",
    "*",
    "=",
    "<",
    "-",
    "+",
    " not ",
    " on ",
];

fn dialect(ix: usize) -> &'static dyn Dialect {
    driver::by_id(DIALECTS[ix]).unwrap().dialect()
}

/// Every statement of the fixtures that isn't too long to try often.
fn statements(ix: usize) -> &'static [&'static str] {
    static ALL: [OnceLock<Vec<&str>>; 3] = [const { OnceLock::new() }; 3];
    ALL[ix].get_or_init(|| {
        let mut all = Vec::new();
        for text in VALID[ix] {
            let statements = dialect(ix).split(text);
            all.extend(statements.iter().map(|one| &text[one.range.start..one.end]));
        }
        all.retain(|statement| statement.len() < 500);
        all
    })
}

fn catalog() -> Catalog {
    let table = |name: &str, columns: &[&str]| Relation {
        name: name.into(),
        columns: columns
            .iter()
            .map(|name| Column {
                name: (*name).into(),
                type_name: "text".into(),
                ..Column::default()
            })
            .collect(),
        ..Relation::default()
    };
    let routine = |name: &str, kind| Routine {
        name: name.into(),
        kind,
        returns: Some("integer".into()),
        ..Routine::default()
    };
    let schema = |name: &str, relations, routines| {
        Arc::new(Schema {
            name: name.into(),
            loaded: true,
            relations,
            routines,
            ..Schema::default()
        })
    };
    let tables = || {
        vec![
            table("orders", &["id", "customer_id", "total", "note", "placed"]),
            table("customers", &["id", "name"]),
            table("items", &["id", "order_id", "amount"]),
            table("Odd Table", &["Odd Name", "日本"]),
        ]
    };
    let routines = vec![
        routine("count", RoutineKind::Aggregate),
        routine("lower", RoutineKind::Function),
    ];
    Catalog {
        schemas: vec![
            schema("checks", tables(), routines),
            schema("main", tables(), vec![]),
        ],
        server: None,
    }
}

/// A place in the text.
#[track_caller]
fn is_inside(text: &str, range: &Range<usize>) {
    assert!(
        range.start <= range.end && text.get(range.clone()).is_some(),
        "{range:?} is no part of the text"
    );
}

/// Changes in the order of the text, without overlaps. Gives the text with them.
#[track_caller]
fn apply(text: &str, edits: &[(Range<usize>, String)]) -> String {
    let mut changed = text.to_owned();
    let mut before = text.len();
    for (range, new) in edits.iter().rev() {
        is_inside(text, range);
        assert!(range.end <= before, "{edits:?} overlap");
        before = range.start;
        changed.replace_range(range.clone(), new);
    }
    changed
}

/// A few places to put the cursor, and always the end.
fn places(text: &str) -> Vec<usize> {
    let mut dice = Dice(text.len() as u64);
    let mut places: Vec<_> = (0..6).map(|_| boundary(&mut dice, text)).collect();
    places.push(text.len());
    places
}

fn lex(sql: &str, dialect: &dyn Dialect) -> Vec<Token> {
    let all: Vec<Token> = tokens(sql, dialect.lex_rules()).collect();
    let mut end = 0;
    for (ix, token) in all.iter().enumerate() {
        is_inside(sql, &token.range);
        assert!(!token.range.is_empty(), "{token:?} is empty");
        assert!(end <= token.range.start, "{token:?} starts too early");
        assert!(
            token.finished || ix + 1 == all.len(),
            "{token:?} goes on to the end, but something follows"
        );
        end = token.range.end;
    }
    all
}

/// What stays the same when SQL is laid out in another way.
fn meaning(sql: &str, dialect: &dyn Dialect) -> Vec<(TokenKind, String)> {
    lex(sql, dialect)
        .into_iter()
        .map(|token| {
            let text = &sql[token.range];
            let is_keyword = token.kind == TokenKind::Word && dialect.keyword(text).is_some();
            match is_keyword {
                true => (token.kind, text.to_ascii_lowercase()),
                false => (token.kind, text.to_owned()),
            }
        })
        .collect()
}

/// Everything that only needs the text.
fn read_text(sql: &str, dialect: &dyn Dialect) {
    let all = lex(sql, dialect);
    let rules = dialect.lex_rules();
    for statements in [dialect.split(sql), split(sql, rules)] {
        let mut end = 0;
        for statement in &statements {
            is_inside(sql, &statement.range);
            is_inside(sql, &statement.body);
            assert!(
                end <= statement.range.start,
                "{statement:?} starts too early"
            );
            assert!(statement.range.start <= statement.body.start);
            assert!(statement.body.end <= statement.range.end);
            assert!(statement.range.end <= statement.end && statement.end <= sql.len());
            assert!(sql.is_char_boundary(statement.end));
            end = statement.end;
        }
        for place in places(sql) {
            assert_eq!(
                statement_at(&statements, place).is_some(),
                !statements.is_empty()
            );
        }
    }
    // Nothing gets lost between statements.
    let statements = split(sql, rules);
    for token in &all {
        let is_kept = statements
            .iter()
            .any(|one| one.range.start <= token.range.start && token.range.end <= one.end);
        let is_nothing = matches!(token.kind, TokenKind::Comment | TokenKind::Semicolon);
        assert!(is_kept || is_nothing, "{token:?} is in no statement");
    }

    for keywords in [KeywordCase::Keep, KeywordCase::Upper, KeywordCase::Lower] {
        for (indent, width) in [(4, 80), (0, 1)] {
            let options = FormatOptions {
                keywords,
                indent,
                width,
            };
            if let Some(tidy) = format(sql, dialect, &options) {
                assert_eq!(meaning(&tidy, dialect), meaning(sql, dialect), "{tidy}");
            }
        }
    }

    let found = parameters(sql, dialect);
    for parameter in &found {
        parameter
            .ranges
            .iter()
            .for_each(|range| is_inside(sql, range));
    }
    let values: Vec<_> = found.into_iter().map(|one| (one, Value::Null)).collect();
    if let Ok(filled) = fill(sql, &values, dialect) {
        for place in places(&filled.sql) {
            assert!(filled.original(place) <= sql.len());
        }
    }

    for range in places(sql).windows(2) {
        let range = range[0].min(range[1])..range[0].max(range[1]);
        if let Some(edit) = toggle_comment(sql, range) {
            is_inside(sql, &edit.range);
        }
    }
    for mention in mentions(sql, rules, "orders", Some("checks")) {
        is_inside(sql, &mention.range);
    }
    redact(sql, rules);
    for (range, _) in risks(dialect, sql) {
        is_inside(sql, &range);
    }
    dialect.classify(sql);
    dialect.risk(sql);
    dialect.read_only_violation(sql);
    dialect.only_reads(sql);
}

/// Everything that looks names up.
fn read_names(sql: &str, dialect: &dyn Dialect, catalog: &Catalog) {
    let path = ["checks".to_owned(), "main".to_owned()];
    let statements = dialect.split(sql);
    let touched = Touched::of(sql, &statements, dialect);
    let known = Known {
        catalog: Some(catalog),
        search_path: Some(&path),
        touched: &touched,
        server: None,
    };
    for statement in &statements {
        let analysis = analyze(sql, statement.body.clone(), dialect);
        for scope in &analysis.scopes {
            is_inside(sql, &scope.range);
            scope
                .clauses
                .iter()
                .for_each(|clause| is_inside(sql, &clause.range));
            for place in places(sql) {
                scope.clause_at(place);
            }
        }
        for reference in &analysis.references {
            is_inside(sql, &reference.range);
        }
        for place in places(sql) {
            analysis.scope_at(place);
            analysis.reference_at(place);
        }

        let text = &sql[statement.body.clone()];
        understands(text, dialect);
        for problem in check(text, dialect, &known, &HashSet::new()) {
            is_inside(text, &problem.range);
            for fix in &problem.fixes {
                let fixed = apply(text, &fix.edits);
                let cursor = fix.cursor.unwrap_or_default();
                assert!(fixed.is_char_boundary(cursor), "{fix:?}");
            }
        }
    }

    let script = Script {
        sql,
        statements: &statements,
        dialect,
        catalog,
        search_path: &path,
    };
    for offset in places(sql) {
        let found = complete(&Request {
            sql,
            offset,
            dialect,
            catalog,
            search_path: &path,
            keywords: KeywordCase::Keep,
            aliases: true,
        });
        is_inside(sql, &found.range);
        for item in &found.items {
            let cursor = item.cursor.unwrap_or_default();
            assert!(item.insert.is_char_boundary(cursor), "{item:?}");
        }

        script
            .name_at(offset)
            .inspect(|name| is_inside(sql, &name.range));
        for name in script.uses(offset) {
            is_inside(sql, &name.range);
        }
        if let Some((range, _)) = script.definition(offset) {
            is_inside(sql, &range);
        }
        script.describe(offset);
        if let Ok(edits) = script.rename(offset, "new name") {
            apply(sql, &edits);
        }
        for action in script.actions(offset) {
            apply(sql, &action.edits);
        }
    }
}

/// A dialect and text for it that is broken in some way.
fn broken(dice: &mut Dice) -> (usize, String) {
    let ix = dice.below(DIALECTS.len());
    let valid = statements(ix);
    let mut text = (*dice.pick(valid)).to_owned();
    if dice.one_in(4) {
        text.push('\n');
        text.push_str(dice.pick(valid));
    }
    let text = match dice.below(8) {
        0 => jumble(dice, &PIECES, 30),
        1 => text[..boundary(dice, &text)].to_owned(),
        _ => garble(dice, &text, &PIECES),
    };
    (ix, text)
}

#[test]
fn broken_text_is_read() {
    each_seed(1500, broken, |(ix, sql)| read_text(sql, dialect(*ix)));
}

#[test]
fn names_in_broken_text_are_looked_up() {
    let catalog = catalog();
    each_seed(600, broken, |(ix, sql)| {
        read_names(sql, dialect(*ix), &catalog);
    });
}

#[test]
fn text_is_read_while_it_is_typed() {
    let catalog = catalog();
    let make = |dice: &mut Dice| {
        let ix = dice.below(DIALECTS.len());
        let mut text = (*dice.pick(statements(ix))).to_owned();
        // More than one byte each, so that every cut inside of one is tried.
        text = text
            .replacen("orders", "\"日本\"", 1)
            .replacen("'", "'é", 1);
        let mut end = boundary(&mut Dice(dice.next()), &text).clamp(1, 300);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        (ix, text)
    };
    each_seed(40, make, |(ix, sql)| {
        let ends = sql.char_indices().map(|(at, _)| at).chain([sql.len()]);
        for end in ends {
            read_text(&sql[..end], dialect(*ix));
            read_names(&sql[..end], dialect(*ix), &catalog);
        }
    });
}

/// Text that goes deeper than anybody types, in one line. With
/// `OTTERBASE_TEST_SEEDS` it goes deeper, which takes half a minute.
#[test]
fn deep_text_is_read() {
    let depth = match std::env::var_os("OTTERBASE_TEST_SEEDS") {
        Some(_) => 1_000,
        None => 150,
    };
    let catalog = catalog();
    let nests = [
        ("(", ")"),
        ("select (", ")"),
        ("select (select ", ")"),
        ("select 1 from (select 1 from ", ") a"),
        ("select 1 where a in (select 1 where ", ")"),
        ("select case when ", " then 1 end"),
        ("select not ", ""),
        ("select - ", ""),
        ("select a[", "]"),
        ("with a as (", ") select 1"),
        ("select f(", ")"),
        ("begin ", " end;"),
        ("/* ", " */"),
        ("select 1 union (", ")"),
        ("select 1 + (", ")"),
        ("create table a (b int check (", "))"),
        ("select * from a join (", ") on true"),
        ("if 1 then ", " end if;"),
        ("select '", "'"),
        ("select 1 or ", ""),
        ("select 1; ", ""),
    ];
    for (ix, name) in DIALECTS.iter().enumerate() {
        for (open, close) in nests {
            for is_closed in [false, true] {
                let mut sql = open.repeat(depth);
                sql.push('1');
                if is_closed {
                    sql.push_str(&close.repeat(depth));
                }
                if std::env::var_os("OTTERBASE_TEST_TRACE").is_some() {
                    eprintln!("{name} {open:?} {is_closed}");
                }
                let limit = std::time::Instant::now();
                read_text(&sql, dialect(ix));
                read_names(&sql, dialect(ix), &catalog);
                let took = limit.elapsed().as_secs();
                assert!(took < 30, "{open:?} {name} took {took} s");
            }
        }
    }
}
