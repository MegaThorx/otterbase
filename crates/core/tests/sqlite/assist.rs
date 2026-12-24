//! Help with writing SQL: names, completion, mistakes, and formatting.

use std::collections::HashSet;

use otterbase_core::{
    catalog::*,
    sql::{
        analysis::{ReferenceKind, analyze},
        check::{Known, ProblemKind, Touched, check, understands},
        complete::{Request, complete},
        format::{FormatOptions, KeywordCase, format, same_meaning},
        navigate::{Script, Symbol},
    },
};

use crate::{File, common::fetch};

const SCHEMA: &str = "
create table customers (id integer primary key, name text not null, \"full address\" text);
create table orders (id integer primary key, customer integer references customers (id),
    total real, data);
create view names as select name from customers;
create virtual table words using fts5(word, body);
create table pairs (a text, b text, primary key (a, b)) without rowid, strict;
";

/// Statements with everything SQLite adds to the language.
const VALID: &[&str] = &[
    "select rowid, * from customers where name glob 'a*' or name regexp 'b' or name match 'c'",
    "select [id], `name`, \"full address\", 'it''s', x'00ff', 0x1f, 1e3, 1_000 from customers",
    "select data -> '$.a', data ->> 1, total is not null, total is 1, total == 2 from orders",
    "select * from orders indexed by sqlite_autoindex_pairs_1, pairs not indexed limit 5, 10",
    "select iif(total > 1, 'a', 'b'), cast(total as integer), total collate nocase from orders",
    "select count(*) filter (where total > 1), group_concat(data, ', ' order by id) from orders",
    "select sum(total) over (partition by customer order by id rows between 1 preceding and \
     current row exclude ties) from orders window w as (order by id)",
    "select e.key, value from orders, json_each(orders.data) as e where e.type = 'text'",
    "select highlight(words, 0, '<b>', '</b>') from words where words match 'a' order by rank",
    "select name, total from customers c left join orders o on o.customer = c.id group by 1",
    "select total from orders full outer join customers using (id) where customer in (1, 2)",
    "with recursive n(i) as (values (1) union all select i + 1 from n where i < 5) select i from n",
    "with a as materialized (select 1 as x) select x from a union select id from orders",
    "values (1, 'a'), (2, 'b')",
    "insert or ignore into customers (id, name) values (1, 'a') returning id, rowid",
    "insert into customers (id, name) values (1, 'a') on conflict (id) do update set \
     name = excluded.name where excluded.name <> name",
    "insert into customers default values",
    "replace into orders (id, total) select id, 1.5 from customers",
    "update or replace orders set (total, data) = (1, 2) where id = 1 returning *",
    "update orders set total = c.id from customers c where c.id = customer",
    "delete from orders where rowid in (select id from customers) returning id",
    "create table if not exists t2 (a integer primary key autoincrement, b text default (1 + 2), \
     c integer as (a * 2) stored, check (a > 0), unique (b collate nocase)) strict",
    "create temp table t3 as select * from orders",
    "create unique index if not exists i on orders (total desc, lower(data)) where total > 0",
    "create trigger tr after update of total on orders for each row when new.total > 1 begin \
     update customers set name = 'x' where id = new.customer; select raise(abort, 'no'); end",
    "create virtual table v using fts5(a, b unindexed, tokenize = 'porter ascii')",
    "create view v2 (x) as select id from orders",
    "alter table orders rename column total to amount",
    "alter table orders add column note text",
    "drop table if exists orders",
    "pragma main.table_info('orders')",
    "attach 'x.db' as other",
    "explain query plan select * from orders",
    "vacuum main into 'copy.db'",
    "reindex orders",
    "analyze main.orders",
    "begin immediate",
    "savepoint a",
    "release savepoint a",
];

fn catalog(file: &File) -> std::sync::Arc<Catalog> {
    let what = Introspect {
        schemas: Schemas::User,
        definitions: true,
        ..Introspect::default()
    };
    let read = file.connection.introspect(what).recv_blocking();
    read.unwrap().unwrap().into()
}

#[test]
fn finds_mistakes_and_nothing_else() {
    let file = File::new(SCHEMA);
    let session = file.session();
    let dialect = file.connection.driver().dialect();
    let settings = dialect.examining_settings().unwrap();
    fetch(&session, settings).unwrap();
    let catalog = catalog(&file);
    let path = ["main".to_owned()];
    let touched = Touched::default();
    let known = Known {
        catalog: Some(&catalog),
        search_path: Some(&path),
        touched: &touched,
        server: Some(file.connection.server()),
    };
    let warnings = |sql: &str| -> Vec<ProblemKind> {
        let problems = check(sql, dialect, &known, &HashSet::new());
        problems.into_iter().map(|problem| problem.kind).collect()
    };
    let examine = |sql: &str| session.examine(sql).recv_blocking().unwrap().unwrap();
    for sql in VALID {
        let is_index = sql.contains("indexed by");
        if !is_index {
            assert_eq!(examine(sql), Ok(()), "{sql}");
        }
        assert_eq!(warnings(sql), [], "{sql}");
    }
    let understood = VALID.iter().filter(|sql| understands(sql, dialect));
    assert!(understood.count() > 5);

    assert_eq!(warnings("delete from orders"), [ProblemKind::MissingWhere]);
    assert_eq!(
        warnings("select * from orders where total = null"),
        [ProblemKind::NullComparison]
    );
    // Those are for SQLite to say.
    assert_eq!(warnings("select nothing from nowhere"), []);
    assert_eq!(warnings("select from where"), []);
    for (sql, at, kind) in [
        ("select id frm orders o", "o", "Syntax"),
        ("select id, from orders", "from", "Syntax"),
        ("select 'abc", "'abc", "Syntax"),
        ("select (1", "", "Syntax"),
        ("select 1 from \"no where\"", "\"no where\"", "Names"),
        ("select 1 from orders, main.nowhere", "nowhere", "Names"),
        ("select o.totl from orders o", "o.totl", "Names"),
        ("select nosuch(1) from orders", "nosuch", "Names"),
        ("select id from orders, customers", "id", "Names"),
        ("insert into orders values (1, 2)", "orders", "Names"),
        ("create table orders (a)", "orders", "Names"),
        ("drop view nowhere", "nowhere", "Names"),
    ] {
        let error = examine(sql).unwrap_err();
        assert!(dialect.certain_mistake(&error).is_some(), "{sql} {error}");
        let is_syntax = kind == "Syntax";
        assert_eq!(
            dialect.is_syntax_mistake(&error),
            is_syntax,
            "{sql} {error}"
        );
        if at.is_empty() {
            continue;
        }
        let offset = error.offset.unwrap_or(usize::MAX);
        let there = sql.get(offset..).unwrap_or_default();
        assert!(
            there.starts_with(at),
            "{sql}: {} at {offset}",
            error.message
        );
    }
}

#[test]
fn formatting_keeps_the_meaning() {
    let file = File::new(SCHEMA);
    let dialect = file.connection.driver().dialect();
    let options = FormatOptions::default();
    for sql in VALID {
        let first = format(sql, dialect, &options);
        let first = first.unwrap_or_else(|| panic!("{sql}"));
        assert!(same_meaning(sql, &first, dialect), "{first}");
        assert_eq!(format(&first, dialect, &options).as_ref(), Some(&first));
        let session = file.session();
        if !sql.contains("indexed by") {
            let answer = session.examine(&first).recv_blocking().unwrap();
            assert_eq!(answer, Some(Ok(())), "{first}");
        }
    }
    let trigger = VALID.iter().find(|sql| sql.contains("trigger")).unwrap();
    println!("{}", format(trigger, dialect, &options).unwrap());
}

#[test]
fn understands_names() {
    let file = File::new(SCHEMA);
    let dialect = file.connection.driver().dialect();
    let names = |sql: &str| -> String {
        let analysis = analyze(sql, 0..sql.len(), dialect);
        let names = analysis.references.iter().map(|name| {
            let kind = match name.kind {
                ReferenceKind::Table => "t",
                ReferenceKind::Column => "c",
                ReferenceKind::TargetColumn => "s",
                ReferenceKind::Function => "f",
                ReferenceKind::Type => "y",
            };
            format!("{kind}:{}", &sql[name.range.clone()])
        });
        names.collect::<Vec<_>>().join(" ")
    };
    for (sql, expected) in [
        (
            "insert or replace into orders (id, total) values (1, 2)",
            "t:orders s:id s:total",
        ),
        (
            "replace into orders (id) select id from customers",
            "t:orders s:id c:id t:customers",
        ),
        (
            "update or ignore orders set total = id where [data] glob 'a'",
            "t:orders s:total c:id c:[data]",
        ),
        (
            "select a from t indexed by i where b is not c limit 1, 2",
            "c:a t:t c:b c:c",
        ),
        ("select a from t not indexed where b", "c:a t:t c:b"),
        (
            "select a collate nocase, sum(b) over (order by c rows unbounded preceding \
             exclude ties) from t where d not regexp e",
            "c:a f:sum c:b c:c t:t c:d c:e",
        ),
        (
            "create trigger x after insert on t begin update or ignore u set a = new.b; \
             insert or replace into v (c) values (1); end",
            "t:t t:u s:a c:new.b t:v s:c",
        ),
        ("pragma table_info(orders)", ""),
        ("explain query plan select a from t", "c:a t:t"),
    ] {
        assert_eq!(names(sql), expected, "{sql}");
    }
}

#[test]
fn completes_and_navigates() {
    let file = File::new(SCHEMA);
    let dialect = file.connection.driver().dialect();
    let catalog = catalog(&file);
    let path = ["main".to_owned()];
    let labels = |marked: &str| -> Vec<String> {
        let offset = marked.find('|').unwrap();
        let sql = marked.replacen('|', "", 1);
        let found = complete(&Request {
            sql: &sql,
            offset,
            dialect,
            catalog: &catalog,
            search_path: &path,
            keywords: KeywordCase::Keep,
            aliases: false,
        });
        found.items.into_iter().map(|item| item.label).collect()
    };
    let first = |marked: &str, expected: &str| {
        let labels = labels(marked);
        assert_eq!(
            labels.first().map(String::as_str),
            Some(expected),
            "{marked} {labels:?}"
        );
    };
    first("select * from cus|", "customers");
    first("select na| from customers", "name");
    first("select o.tot| from orders o", "total");
    first("select strft|", "strftime");
    first("prag|", "pragma");
    first("repl|", "replace into");
    first("update orders set tot|", "total");
    first(
        "select * from customers c join orders o on |",
        "o.customer = c.id",
    );
    let all = labels("cre| table x (a)");
    assert!(!all.iter().any(|label| label.contains("role")), "{all:?}");

    let sql = "select o.total from orders o; select word from main.words";
    let statements = dialect.split(sql);
    let script = Script {
        sql,
        statements: &statements,
        dialect,
        catalog: &catalog,
        search_path: &path,
    };
    let symbol = |at: &str| script.name_at(sql.find(at).unwrap()).unwrap().symbol;
    let Symbol::Object(column) = symbol("total") else {
        panic!()
    };
    assert_eq!(column.name.name, "orders");
    let Symbol::Object(words) = symbol("words") else {
        panic!()
    };
    assert_eq!(words.name.schema, "main");
    assert_eq!(script.uses(sql.find("o;").unwrap()).len(), 2);
}
