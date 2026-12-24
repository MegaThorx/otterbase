//! The checks must never complain about SQL that works. This tries all the SQL
//! at hand: the views of the server, what Otterbase itself sends, and
//! `fixtures/valid.sql`.

mod common;

use std::collections::HashSet;

use common::{fetch, open_url, own_servers, run, url};
use otterbase_core::{
    Connection, Dialect,
    catalog::{Catalog, Introspect, ObjectKind, ObjectName, ObjectRef, RelationKind, Schemas},
    dialect::tokens,
    sql::{
        check::{Known, Problem, Touched, check, names, outdated, understands},
        navigate::{Script, apply},
    },
};

const FIXTURE: &str = include_str!("fixtures/checks.sql");
const VALID: &str = include_str!("fixtures/valid.sql");

fn catalog(connection: &Connection) -> Catalog {
    let names = ["checks", "pg_catalog", "information_schema", "public"];
    let what = Introspect {
        schemas: Schemas::Named(names.map(str::to_owned).into()),
        ..Introspect::default()
    };
    connection
        .introspect(what)
        .recv_blocking()
        .unwrap()
        .unwrap()
}

fn problems(sql: &str, catalog: &Catalog, dialect: &dyn Dialect, path: &[&str]) -> Vec<Problem> {
    let path: Vec<String> = path.iter().map(|name| (*name).to_owned()).collect();
    let known = Known {
        catalog: Some(catalog),
        search_path: Some(&path),
        touched: &Touched::default(),
        server: None,
    };
    check(sql, dialect, &known, &HashSet::new())
}

fn urls() -> Vec<String> {
    url().into_iter().chain(own_servers()).collect()
}

/// Prints what is wrong and how much was understood.
struct Tally {
    total: usize,
    understood: usize,
    wrong: Vec<String>,
}

impl Tally {
    fn new() -> Self {
        Self {
            total: 0,
            understood: 0,
            wrong: Vec::new(),
        }
    }

    fn add(&mut self, sql: &str, catalog: &Catalog, dialect: &dyn Dialect, path: &[&str]) {
        self.total += 1;
        self.understood += usize::from(understands(sql, dialect));
        for problem in problems(sql, catalog, dialect, path) {
            let from = sql.floor_char_boundary(problem.range.start.saturating_sub(60));
            let to = sql.ceil_char_boundary((problem.range.end + 60).min(sql.len()));
            self.wrong.push(format!(
                "{:?} {:?}: {}\n    …{}…",
                problem.kind,
                &sql[problem.range.clone()],
                problem.message,
                &sql[from..to],
            ));
        }
    }

    #[track_caller]
    fn finish(self, what: &str, least: f64) {
        let share = self.understood as f64 / self.total.max(1) as f64;
        eprintln!("{what}: {} of {} understood", self.understood, self.total);
        assert!(self.wrong.is_empty(), "{what}:\n{}", self.wrong.join("\n"));
        // Being silent about everything would be easy.
        assert!(share >= least, "{what}: only {share:.2} understood");
    }
}

#[test]
fn views_of_the_server_are_fine() {
    for url in urls() {
        let (_core, connection) = open_url(&url, |_| {});
        run(connection.metadata(), FIXTURE);
        let catalog = catalog(&connection);
        let dialect = connection.dialect();
        let views = "select schemaname, viewname, pg_get_viewdef(format('%I.%I', schemaname, \
                     viewname)::regclass) from pg_catalog.pg_views \
                     where schemaname in ('pg_catalog', 'information_schema', 'checks')";
        let mut tally = Tally::new();
        let session = connection.metadata();
        // Written for this path: `introspect` empties it.
        run(session, "set search_path = pg_catalog");
        for row in fetch(session, views).unwrap().iter() {
            let sql = row.get(2).unwrap();
            tally.add(sql, &catalog, dialect, &["pg_catalog"]);
        }
        assert!(tally.total > 100);
        tally.finish(&format!("views of {}", connection.server().major), 0.9);
    }
}

#[test]
fn rare_syntax_is_fine() {
    let Some(url) = url() else { return };
    let (_core, connection) = open_url(&url, |_| {});
    run(connection.metadata(), FIXTURE);
    let catalog = catalog(&connection);
    let dialect = connection.dialect();
    let mut tally = Tally::new();
    let (mut skipped, mut refused) = (Vec::new(), Vec::new());
    for statement in dialect.split(VALID) {
        let sql = &VALID[statement.body];
        // The file is only worth something if the server agrees.
        let lower = sql.to_ascii_lowercase();
        if !lower.starts_with("create") && !lower.starts_with("explain") {
            if let Err(error) = fetch(connection.metadata(), &format!("prepare p as {sql}")) {
                refused.push(format!("{error}\n{sql}"));
                continue;
            }
            run(connection.metadata(), "deallocate p");
        }
        if !understands(sql, dialect) {
            skipped.push(sql);
        }
        tally.add(sql, &catalog, dialect, &["pg_catalog", "public"]);
    }
    assert!(refused.is_empty(), "{}", refused.join("\n"));
    eprintln!("not understood:\n{}", skipped.join("\n"));
    tally.finish("rare syntax", 0.95);
}

/// Everything that Otterbase itself sends to a server.
#[test]
fn our_own_queries_are_fine() {
    let Some(url) = url() else { return };
    let (core, connection) = open_url(&url, |_| {});
    run(connection.metadata(), FIXTURE);
    let what = Introspect {
        schemas: Schemas::Named(vec!["checks".into()]),
        server_objects: true,
        definitions: true,
        ..Introspect::default()
    };
    connection
        .introspect(what)
        .recv_blocking()
        .unwrap()
        .unwrap();
    let table = ObjectName::new("checks", "orders");
    connection
        .describe_table(&table)
        .recv_blocking()
        .unwrap()
        .unwrap();
    let object = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), table);
    connection.usages(&object).recv_blocking().unwrap().unwrap();
    connection
        .sizes("checks", None)
        .recv_blocking()
        .unwrap()
        .unwrap();
    let catalog = catalog(&connection);
    let dialect = connection.dialect();
    let mut tally = Tally::new();
    for entry in core.log().recent() {
        for statement in dialect.split(&entry.sql) {
            let sql = &entry.sql[statement.body];
            let first = sql.split_whitespace().next().unwrap_or_default();
            if ["select", "with"].contains(&first.to_ascii_lowercase().as_str()) {
                tally.add(sql, &catalog, dialect, &["pg_catalog"]);
            }
        }
    }
    assert!(tally.total > 20);
    tally.finish("our own", 0.95);
}

/// Breaks valid statements in many ways and lets the server decide: where it
/// sees no mistake, the checks must not either.
#[test]
fn the_server_agrees_with_every_error() {
    let Some(url) = url() else { return };
    let (_core, connection) = open_url(&url, |_| {});
    let session = connection.metadata();
    run(session, FIXTURE);
    let catalog = catalog(&connection);
    let dialect = connection.dialect();
    let words = [
        "id", "nothing", "o", "total", "name", "null", "1", ",", "and", "by", "join", "where",
        "from", "(", ")", "as", "order", "distinct", "count(*)", "group by", "or", "not", "'x'",
    ];
    let mut wrong = Vec::new();
    // Names that don't exist, and how many of them were found.
    let (mut tried, mut unknown, mut found) = (0, 0, 0);
    for statement in dialect.split(VALID) {
        let sql = &VALID[statement.body];
        let lower = sql.to_ascii_lowercase();
        if lower.starts_with("create") || lower.starts_with("explain") {
            continue;
        }
        for (ix, token) in tokens(sql, dialect.lex_rules()).enumerate() {
            // A few of all these words for each token, always the same ones.
            let some = (0..5).map(|step| words[(ix * 5 + step * 7 + sql.len()) % words.len()]);
            for new in some.chain([""]) {
                let broken = format!(
                    "{}{new}{}",
                    &sql[..token.range.start],
                    &sql[token.range.end..]
                );
                // One statement each, which changes nothing.
                if dialect.split(&broken).len() != 1 {
                    continue;
                }
                tried += 1;
                let errors: Vec<Problem> =
                    problems(&broken, &catalog, dialect, &["pg_catalog", "public"])
                        .into_iter()
                        .filter(|problem| problem.kind.is_error())
                        .collect();
                let answer = fetch(session, &format!("prepare p as {broken}"));
                match answer {
                    Ok(_) => {
                        run(session, "deallocate p");
                        if let Some(problem) = errors.first() {
                            wrong.push(format!("{}\n    {broken}", problem.message));
                        }
                    }
                    Err(error) => {
                        let is_name = matches!(error.code.as_deref(), Some("42703" | "42P01"));
                        unknown += usize::from(is_name);
                        found += usize::from(is_name && !errors.is_empty());
                    }
                }
            }
        }
    }
    eprintln!("{tried} tried, {found} of {unknown} unknown names found");
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    assert!(found * 10 > unknown * 8);
}

#[test]
fn notices_that_the_catalog_is_out_of_date() {
    let Some(url) = url() else { return };
    let (_core, connection) = open_url(&url, |_| {});
    let session = connection.metadata();
    run(
        session,
        "drop schema if exists checks_fresh cascade; create schema checks_fresh; \
         create table checks_fresh.fresh_otters (id int, name text); \
         create function checks_fresh.fresh_feed() returns int language sql as 'select 1'",
    );
    let what = Introspect {
        schemas: Schemas::Named(vec!["checks_fresh".into(), "pg_catalog".into()]),
        ..Introspect::default()
    };
    let catalog = connection.introspect(what).recv_blocking().unwrap();
    let catalog = catalog.unwrap();
    let dialect = connection.dialect();
    let ask = |sql: &str| {
        let names = names(sql, dialect).unwrap();
        let list: Vec<_> = names.iter().map(String::as_str).collect();
        let rows = fetch(session, &dialect.names_query(&list).unwrap()).unwrap();
        let outdated = outdated(&catalog, &names, &rows);
        outdated.into_iter().collect::<Vec<_>>()
    };
    let statements = [
        "select nme from checks_fresh.fresh_otters",
        "select fresh_feed(), lower('A'), * from fresh_rivers, pg_class",
        "select * from checks_newer.t",
    ];
    for sql in statements {
        assert!(ask(sql).is_empty(), "{sql}");
    }
    run(
        session,
        "alter table checks_fresh.fresh_otters add nme text; \
         create view checks_fresh.fresh_rivers as select 1 as id",
    );
    assert_eq!(ask(statements[0]), ["checks_fresh"]);
    assert_eq!(ask(statements[1]), ["checks_fresh"]);
    assert!(ask("select 1 from pg_class").is_empty());
    run(session, "drop function checks_fresh.fresh_feed()");
    assert_eq!(ask("select fresh_feed()"), ["checks_fresh"]);
    run(session, "drop schema checks_fresh cascade");
    assert_eq!(ask("select checks_fresh.x()"), ["checks_fresh"]);
}

/// Renames every alias and query, and applies every offered change. If the
/// server took the statement before, it must take it afterwards.
#[test]
fn changes_leave_statements_working() {
    let Some(url) = url() else { return };
    let (_core, connection) = open_url(&url, |_| {});
    let session = connection.metadata();
    run(session, FIXTURE);
    let catalog = catalog(&connection);
    let dialect = connection.dialect();
    let path = ["pg_catalog", "public"].map(str::to_owned);
    run(session, "set search_path = public");
    let works = |sql: &str| {
        let answer = fetch(session, &format!("prepare p as {sql}"));
        answer.map(|_| run(session, "deallocate p"))
    };
    let (mut renamed, mut refused, mut changed) = (0, 0, 0);
    let mut wrong = Vec::new();
    for statement in dialect.split(VALID) {
        let sql = &VALID[statement.body];
        if works(sql).is_err() {
            continue;
        }
        let statements = dialect.split(sql);
        let script = Script {
            sql,
            statements: &statements,
            dialect,
            catalog: &catalog,
            search_path: &path,
        };
        for token in tokens(sql, dialect.lex_rules()) {
            let at = token.range.start;
            let mut results = Vec::new();
            if script
                .name_at(at)
                .is_some_and(|name| script.is_local(&name))
            {
                match script.rename(at, "Quite New") {
                    Ok(edits) => {
                        renamed += 1;
                        results.push(apply(sql, &edits));
                    }
                    Err(_) => refused += 1,
                }
            }
            for action in script.actions(at) {
                changed += 1;
                results.push(apply(sql, &action.edits));
            }
            for result in results {
                if let Err(error) = works(&result) {
                    wrong.push(format!("{error}\n    {result}"));
                }
            }
        }
    }
    eprintln!("{renamed} renamed, {refused} refused, {changed} other changes");
    wrong.dedup();
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    assert!(renamed > refused * 5);
}
