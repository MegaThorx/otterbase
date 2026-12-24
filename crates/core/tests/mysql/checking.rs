//! The checks must never complain about SQL that works. The same as in
//! `tests/check.rs` for PostgreSQL.

use std::collections::HashSet;

use crate::{
    common::{fetch, run},
    server::{Server, each},
};
use otterbase_core::{
    Dialect,
    catalog::{Catalog, Introspect, ObjectKind, ObjectName, ObjectRef, RelationKind, Schemas},
    dialect::tokens,
    sql::{
        check::{Known, Problem, Touched, check, names, outdated, understands},
        navigate::{Script, apply},
    },
};

const FIXTURE: &str = include_str!("../fixtures/checks_mysql.sql");
const VALID: &str = include_str!("../fixtures/valid_mysql.sql");
const VALID_MYSQL: &str = include_str!("../fixtures/valid_mysql_8.sql");
const VALID_MARIA: &str = include_str!("../fixtures/valid_mariadb.sql");

struct Checked<'a> {
    server: &'a Server,
    dialect: &'static dyn Dialect,
    catalog: Catalog,
    path: Vec<String>,
}

impl<'a> Checked<'a> {
    fn new(server: &'a Server) -> Self {
        let connection = server.open(|_| ());
        let dialect = connection.dialect();
        run(
            &server.session,
            &FIXTURE.replace("begin select x; end", "select x"),
        );
        if server.is_maria {
            run(&server.session, "create sequence made_up");
        }
        // So that a test on MariaDB is as strict as one on MySQL.
        let rows = fetch(&server.session, "select database()").unwrap();
        let path = rows.iter().next().unwrap().text(0).to_owned();
        let schemas = [&*path, "information_schema"];
        let what = Introspect {
            schemas: Schemas::Named(schemas.map(str::to_owned).into()),
            ..Introspect::default()
        };
        let catalog = connection.introspect(what).recv_blocking().unwrap();
        Self {
            server,
            dialect,
            catalog: catalog.unwrap(),
            path: vec![path],
        }
    }

    fn problems(&self, sql: &str) -> Vec<Problem> {
        let known = Known {
            catalog: Some(&self.catalog),
            search_path: Some(&self.path),
            touched: &Touched::default(),
            server: Some(self.server.session.server()),
        };
        check(sql, self.dialect, &known, &HashSet::new())
    }

    fn valid(&self) -> Vec<&'static str> {
        let own = match self.server.is_maria {
            true => VALID_MARIA,
            false => VALID_MYSQL,
        };
        let split = |all: &'static str| {
            let statements = self.dialect.split(all).into_iter();
            statements.map(move |statement| &all[statement.body])
        };
        split(VALID).chain(split(own)).collect()
    }

    /// Whether the server takes it, without running it.
    fn takes(&self, sql: &str) -> Result<(), otterbase_core::QueryError> {
        let prepare = format!("prepare p from {}", self.dialect.quote_literal(sql));
        fetch(&self.server.session, &prepare)?;
        run(&self.server.session, "deallocate prepare p");
        // MariaDB looks at the table of `insert … select` only later.
        let first = sql.trim_start().to_ascii_lowercase();
        let is_insert = first.starts_with("insert") || first.starts_with("replace");
        if self.server.is_maria && is_insert && !first.contains("returning") {
            fetch(&self.server.session, &format!("explain {sql}"))?;
        }
        Ok(())
    }
}

/// Whether `prepare` takes this kind of statement, and nothing is lost if it is
/// broken in some way.
fn can_prepare(sql: &str) -> bool {
    let first = sql.trim_start_matches('(').split_whitespace().next();
    let first = first.unwrap_or_default().to_ascii_lowercase();
    [
        "select", "with", "values", "table", "insert", "replace", "update", "delete",
    ]
    .contains(&&*first)
}

/// Prints what is wrong and how much was understood.
#[derive(Default)]
struct Tally {
    total: usize,
    skipped: Vec<String>,
    wrong: Vec<String>,
}

impl Tally {
    fn add(&mut self, sql: &str, checked: &Checked) {
        self.total += 1;
        if !understands(sql, checked.dialect) {
            self.skipped.push(sql.to_owned());
        }
        for problem in checked.problems(sql) {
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
        eprintln!("not understood:\n{}", self.skipped.join("\n"));
        let understood = self.total - self.skipped.len();
        let share = understood as f64 / self.total.max(1) as f64;
        eprintln!("{what}: {understood} of {} understood", self.total);
        assert!(self.wrong.is_empty(), "{what}:\n{}", self.wrong.join("\n"));
        assert!(share >= least, "{what}: only {share:.2} understood");
    }
}

#[test]
fn valid_statements_are_fine() {
    each("checking", |server| {
        let checked = Checked::new(server);
        let mut tally = Tally::default();
        let mut refused = Vec::new();
        for sql in checked.valid() {
            if can_prepare(sql)
                && let Err(error) = checked.takes(sql)
            {
                refused.push(format!("{error}\n{sql}"));
                continue;
            }
            tally.add(sql, &checked);
        }
        assert!(refused.is_empty(), "{}", refused.join("\n"));
        tally.finish("valid", 0.9);
    });
}

/// Whole scripts, as they are in a tab: with what they create themselves, and
/// also without a connection.
#[test]
fn scripts_are_fine() {
    const SCRIPTS: [&str; 6] = [
        include_str!("../fixtures/script_mysql.sql"),
        include_str!("../fixtures/ddl_mysql.sql"),
        include_str!("../fixtures/ddl_mysql_8.sql"),
        include_str!("../fixtures/ddl_mariadb.sql"),
        include_str!("../fixtures/alter_mysql.sql"),
        FIXTURE,
    ];
    each("checking_scripts", |server| {
        let checked = Checked::new(server);
        for script in SCRIPTS {
            let statements = checked.dialect.split(script);
            assert!(!statements.is_empty());
            let touched = Touched::of(script, &statements, checked.dialect);
            let alone = Known {
                catalog: None,
                search_path: None,
                touched: &touched,
                server: None,
            };
            let connected = Known {
                catalog: Some(&checked.catalog),
                search_path: Some(&checked.path),
                touched: &touched,
                server: Some(server.session.server()),
            };
            for statement in &statements {
                let sql = &script[statement.body.clone()];
                for known in [&alone, &connected] {
                    // To delete everything is allowed, just unusual.
                    let mut found = check(sql, checked.dialect, known, &HashSet::new());
                    found.retain(|one| one.kind.is_error());
                    assert!(found.is_empty(), "{sql}\n{found:#?}");
                }
            }
        }
    });
}

/// Views as the server writes them, with everything in backticks.
#[test]
fn views_of_the_server_are_fine() {
    each("checking_views", |server| {
        let checked = Checked::new(server);
        let views = "select view_definition from information_schema.views \
                     where table_schema in ('sys', database())";
        let mut tally = Tally::default();
        for row in fetch(&server.session, views).unwrap().iter() {
            tally.add(row.text(0), &checked);
        }
        assert!(tally.total > 50);
        tally.finish("views", 0.95);
    });
}

/// Everything that Otterbase itself sends to a server.
#[test]
fn our_own_queries_are_fine() {
    each("checking_own", |server| {
        let checked = Checked::new(server);
        let connection = server.open(|_| ());
        let what = Introspect {
            schemas: Schemas::Named(checked.path.clone()),
            server_objects: true,
            definitions: true,
            ..Introspect::default()
        };
        connection
            .introspect(what)
            .recv_blocking()
            .unwrap()
            .unwrap();
        let table = ObjectName::new(&*checked.path[0], "orders");
        let described = connection.describe_table(&table).recv_blocking();
        described.unwrap().unwrap();
        let object = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), table);
        connection.usages(&object).recv_blocking().unwrap().unwrap();
        connection
            .sizes(&checked.path[0], None)
            .recv_blocking()
            .unwrap()
            .unwrap();
        let mut tally = Tally::default();
        for entry in server.core.log().recent() {
            for statement in checked.dialect.split(&entry.sql) {
                let sql = &entry.sql[statement.body];
                if can_prepare(sql) {
                    tally.add(sql, &checked);
                }
            }
        }
        assert!(tally.total > 20);
        tally.finish("our own", 0.95);
    });
}

/// Breaks valid statements in many ways and lets the server decide: where it
/// sees no mistake, the checks must not either.
#[test]
fn the_server_agrees_with_every_error() {
    const WORDS: [&str; 26] = [
        "id", "nothing", "o", "total", "name", "null", "1", ",", "and", "by", "join", "where",
        "from", "(", ")", "as", "order", "distinct", "count(*)", "group by", "or", "not", "'x'",
        "Orders", "`id`", "limit",
    ];
    each("checking_errors", |server| {
        let checked = Checked::new(server);
        if server.is_maria {
            // The strictest it can be
            run(
                &server.session,
                "set sql_mode = concat(@@sql_mode, ',ONLY_FULL_GROUP_BY')",
            );
        }
        let mut wrong = Vec::new();
        // Names that don't exist, and how many of them were found.
        let (mut tried, mut unknown, mut found) = (0, 0, 0);
        for sql in checked.valid() {
            if !can_prepare(sql) {
                continue;
            }
            for (ix, token) in tokens(sql, checked.dialect.lex_rules()).enumerate() {
                // A few of all these words for each token, always the same ones.
                let some = (0..5).map(|step| WORDS[(ix * 5 + step * 7 + sql.len()) % WORDS.len()]);
                for new in some.chain([""]) {
                    let (before, after) = (&sql[..token.range.start], &sql[token.range.end..]);
                    let broken = format!("{before}{new}{after}");
                    if checked.dialect.split(&broken).len() != 1 || !can_prepare(&broken) {
                        continue;
                    }
                    tried += 1;
                    let problems = checked.problems(&broken).into_iter();
                    let errors: Vec<_> = problems.filter(|one| one.kind.is_error()).collect();
                    match checked.takes(&broken) {
                        Ok(()) => {
                            if let Some(problem) = errors.first() {
                                wrong.push(format!("{}\n    {broken}", problem.message));
                            }
                        }
                        Err(error) => {
                            let is_name = matches!(error.code.as_deref(), Some("1054" | "1146"));
                            unknown += usize::from(is_name);
                            found += usize::from(is_name && !errors.is_empty());
                        }
                    }
                }
            }
        }
        eprintln!("{tried} tried, {found} of {unknown} unknown names found");
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
        assert!(found * 10 > unknown * 8, "{found} of {unknown}");
    });
}

#[test]
fn notices_that_the_catalog_is_out_of_date() {
    each("checking_fresh", |server| {
        let checked = Checked::new(server);
        let session = &server.session;
        let schema = &checked.path[0];
        let ask = |sql: &str| {
            let names = names(sql, checked.dialect).unwrap();
            let list: Vec<_> = names.iter().map(String::as_str).collect();
            let rows = fetch(session, &checked.dialect.names_query(&list).unwrap()).unwrap();
            let outdated = outdated(&checked.catalog, &names, &rows);
            outdated.into_iter().collect::<Vec<_>>()
        };
        let statements = [
            "select nme from orders o join MIXED",
            "select fresh(), Twice(1), lower('A'), * from fresh_rivers, Mixed",
            "select * from otter_checking_newer.t",
        ];
        for sql in statements {
            assert!(ask(sql).is_empty(), "{sql}: {:?}", ask(sql));
        }
        run(
            session,
            "alter table orders add nme text; create view fresh_rivers as select 1 as id",
        );
        assert_eq!(ask(statements[0]), [schema.as_str()]);
        assert_eq!(ask(statements[1]), [schema.as_str()]);
        assert!(ask("select 1 from customers").is_empty());
        run(session, "drop function twice");
        assert_eq!(ask("select twice(1)"), [schema.as_str()]);
    });
}

/// Renames every alias and query, and applies every offered change. If the
/// server took the statement before, it must take it afterwards.
#[test]
fn changes_leave_statements_working() {
    each("checking_changes", |server| {
        let checked = Checked::new(server);
        let dialect = checked.dialect;
        let (mut renamed, mut refused, mut changed) = (0, 0, 0);
        let mut wrong = Vec::new();
        for sql in checked.valid() {
            if !can_prepare(sql) || checked.takes(sql).is_err() {
                continue;
            }
            let statements = dialect.split(sql);
            let script = Script {
                sql,
                statements: &statements,
                dialect,
                catalog: &checked.catalog,
                search_path: &checked.path,
            };
            for token in tokens(sql, dialect.lex_rules()) {
                let at = token.range.start;
                let mut results = Vec::new();
                let name = script.name_at(at);
                if name.is_some_and(|name| script.is_local(&name)) {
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
                    if let Err(error) = checked.takes(&result) {
                        wrong.push(format!("{error}\n    {result}"));
                    }
                }
            }
        }
        eprintln!("{renamed} renamed, {refused} refused, {changed} other changes");
        wrong.dedup();
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
        assert!(renamed > refused * 5);
    });
}
