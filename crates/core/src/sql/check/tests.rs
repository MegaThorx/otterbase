use std::{collections::HashSet, sync::Arc};

use super::*;
use crate::{
    catalog::{Column, Constraint, ConstraintKind, Relation, Routine, RoutineKind, Schema},
    driver,
};

fn dialect() -> &'static dyn Dialect {
    driver::by_id("postgres").unwrap().dialect()
}

fn catalog() -> Catalog {
    let table = |name: &str, columns: &[&str]| Relation {
        name: name.into(),
        columns: columns
            .iter()
            .map(|name| Column {
                name: (*name).into(),
                ..Column::default()
            })
            .collect(),
        constraints: vec![Constraint {
            kind: ConstraintKind::PrimaryKey,
            columns: vec![columns[0].into()],
            ..Constraint::default()
        }],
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
            system: name == "pg_catalog",
            relations,
            routines,
            ..Schema::default()
        })
    };
    let unread = Schema {
        name: "unread".into(),
        ..Schema::default()
    };
    Catalog {
        schemas: vec![
            schema(
                "pg_catalog",
                vec![],
                vec![
                    routine("count", RoutineKind::Aggregate),
                    routine("lower", RoutineKind::Function),
                    routine("now", RoutineKind::Function),
                    routine("sum", RoutineKind::Aggregate),
                ],
            ),
            schema(
                "public",
                vec![
                    table("customers", &["id", "name"]),
                    table("orders", &["id", "customer_id", "total", "userId"]),
                ],
                vec![],
            ),
            schema("shop", vec![table("prices", &["id", "amount"])], vec![]),
            Arc::new(unread),
        ],
        server: None,
    }
}

fn path() -> Vec<String> {
    vec!["pg_catalog".into(), "public".into()]
}

fn problems(sql: &str) -> Vec<Problem> {
    let known = Known {
        catalog: Some(&catalog()),
        search_path: Some(&path()),
        touched: &Touched::default(),
        server: None,
    };
    check(sql, dialect(), &known, &HashSet::new())
}

fn apply(sql: &str, fix: &Fix) -> String {
    let mut text = sql.to_owned();
    for (range, new) in fix.edits.iter().rev() {
        text.replace_range(range.clone(), new);
    }
    text
}

/// The only problem: what it marks, what it says, and the text after the first
/// fix, which must have no problem left.
#[track_caller]
fn finds(sql: &str, kind: ProblemKind, marked: &str, message: &str, fixed: &str) {
    let found = problems(sql);
    let [problem] = found.as_slice() else {
        panic!("{sql}: {found:#?}");
    };
    assert_eq!(problem.kind, kind, "{sql}");
    assert_eq!(&sql[problem.range.clone()], marked, "{sql}");
    assert_eq!(problem.message, message, "{sql}");
    let first = problem.fixes.first().map(|fix| apply(sql, fix));
    assert_eq!(first.as_deref().unwrap_or_default(), fixed, "{sql}");
}

#[test]
fn unknown_names_and_the_closest_ones() {
    use ProblemKind::*;
    finds(
        "select * from custmers",
        UnknownTable,
        "custmers",
        "There is no table “custmers”.",
        "select * from customers",
    );
    finds(
        "select * from prices",
        UnknownTable,
        "prices",
        "There is no table “prices”.",
        "select * from shop.prices",
    );
    finds(
        "select * from shpo.prices",
        UnknownSchema,
        "shpo",
        "There is no schema “shpo”.",
        "select * from shop.prices",
    );
    finds(
        "select nmae from customers",
        UnknownColumn,
        "nmae",
        "There is no column “nmae”.",
        "select name from customers",
    );
    // Folded to lower case, it is another name.
    finds(
        "select o.userId from orders o",
        UnknownColumn,
        "userId",
        "“o” has no column “userid”.",
        "select o.\"userId\" from orders o",
    );
    finds(
        "select * from \"Customers\"",
        UnknownTable,
        "\"Customers\"",
        "There is no table “Customers”.",
        "select * from customers",
    );
    finds(
        "select * from customers where name = \"Ann\"",
        UnknownColumn,
        "\"Ann\"",
        "There is no column “Ann”. Text goes in single quotes.",
        "select * from customers where name = 'Ann'",
    );
    finds(
        "select lowr(name) from customers",
        UnknownFunction,
        "lowr",
        "There is no function “lowr”.",
        "select lower(name) from customers",
    );
    finds(
        "select orders.id from orders o",
        UnknownAlias,
        "orders",
        "“orders” is called “o” here.",
        "select o.id from orders o",
    );
    finds(
        "with recent as (select 1) select * from recnt, recent",
        UnknownTable,
        "recnt",
        "There is no table “recnt”.",
        "with recent as (select 1) select * from recent, recent",
    );
    finds(
        "insert into customers (id, nme) values (1, 'a')",
        UnknownColumn,
        "nme",
        "“customers” has no column “nme”.",
        "insert into customers (id, name) values (1, 'a')",
    );
}

#[test]
fn names_of_two_tables() {
    use ProblemKind::*;
    finds(
        "select id from orders o join customers c on c.id = o.customer_id",
        AmbiguousColumn,
        "id",
        "“id” is in o and c.",
        "select o.id from orders o join customers c on c.id = o.customer_id",
    );
    finds(
        "select 1 from orders o join customers o on true",
        DuplicateName,
        "customers o",
        "There are two tables called “o”. Give one an alias.",
        "",
    );
    finds(
        "select 1 from orders o, customers c where o.id > 1",
        CartesianProduct,
        "customers c",
        "No condition connects c with o, so every row is combined with every other.",
        "",
    );
    finds(
        "select 1 from orders o join customers c on o.customer_id = o.id",
        JoinCondition,
        "o.customer_id = o.id",
        "This compares a table with itself, not with c.",
        "",
    );
}

#[test]
fn counts_values() {
    use ProblemKind::*;
    finds(
        "insert into customers (id, name) values (1, 'a'), (2)",
        ValueCount,
        "2",
        "1 value for 2 columns.",
        "",
    );
    finds(
        "values (1, 'a'), (2)",
        ValueCount,
        "2",
        "This row has another number of values than the first one.",
        "",
    );
    finds(
        "insert into customers values (1, 'a', 3)",
        ValueCount,
        "1, 'a', 3",
        "The table has only 2 columns, but there are 3 values.",
        "",
    );
    finds(
        "insert into customers (id, name) select id from orders",
        ValueCount,
        "select id from orders",
        "1 value for 2 columns.",
        "",
    );
    finds(
        "select 1, 2 union select 1",
        ValueCount,
        "select 1",
        "This part has 1 column, but the one before it has 2.",
        "",
    );
}

#[test]
fn grouping() {
    use ProblemKind::*;
    finds(
        "select customer_id, count(*) from orders",
        Grouping,
        "customer_id",
        "customer_id has to be in GROUP BY or inside of an aggregate function.",
        "select customer_id, count(*) from orders group by customer_id",
    );
    finds(
        "select customer_id, total, count(*) from orders group by customer_id order by 1",
        Grouping,
        "total",
        "total has to be in GROUP BY or inside of an aggregate function.",
        "select customer_id, total, count(*) from orders group by customer_id, total order by 1",
    );
    // The primary key decides about the others.
    assert_eq!(
        problems("select id, total, count(*) from orders group by id"),
        []
    );
}

#[test]
fn warnings() {
    use ProblemKind::*;
    let sql = "delete from orders";
    finds(
        sql,
        MissingWhere,
        "delete",
        "This DELETE removes every row of the table.",
        "delete from orders where ",
    );
    assert_eq!(problems(sql)[0].fixes[0].cursor, Some(sql.len() + 7));
    finds(
        "UPDATE orders SET total = 1 RETURNING id",
        MissingWhere,
        "UPDATE",
        "This UPDATE changes every row of the table.",
        "UPDATE orders SET total = 1 WHERE  RETURNING id",
    );
    finds(
        "select 1 from orders where total <> NULL",
        NullComparison,
        "total <> NULL",
        "Nothing equals NULL, so this is never true.",
        "select 1 from orders where total IS NOT NULL",
    );
    finds(
        "with a as (select 1), b as (select 2) select * from b",
        UnusedCte,
        "a",
        "Nothing uses “a”.",
        "with b as (select 2) select * from b",
    );
    finds(
        "with a as (select 1)\nselect 2",
        UnusedCte,
        "a",
        "Nothing uses “a”.",
        "select 2",
    );
}

#[test]
fn syntax_that_is_certainly_wrong() {
    use ProblemKind::Syntax;
    finds(
        "SELCT 1",
        Syntax,
        "SELCT",
        "No statement starts with “SELCT”.",
        "SELECT 1",
    );
    finds(
        "select id, from orders",
        Syntax,
        ",",
        "Nothing follows this comma.",
        "select id from orders",
    );
    finds(
        "select (1 + 2",
        Syntax,
        "(",
        "This parenthesis is never closed.",
        "select (1 + 2)",
    );
    finds(
        "select 1)",
        Syntax,
        ")",
        "There is no opening parenthesis for this “)”.",
        "select 1",
    );
    finds(
        "select 'a\nfrom b",
        Syntax,
        "'a",
        "This text has no closing quote.",
        "",
    );
    finds(
        "select 1 from orders where id = 1 and",
        Syntax,
        "and",
        "Something is missing after “and”.",
        "",
    );
}

/// Whatever isn't certain is left alone.
#[test]
fn stays_silent_if_in_doubt() {
    let catalog = catalog();
    let wrong = [
        "select * from missing",
        "select * from missing.missing",
        "select missing from orders",
        "select missing(1) from orders",
    ];
    let silent = |known: &Known, sql: &str| {
        assert_eq!(check(sql, dialect(), known, &HashSet::new()), [], "{sql}");
    };
    let nothing = Touched::default();
    for sql in wrong {
        let known = Known {
            catalog: None,
            search_path: Some(&path()),
            touched: &nothing,
            server: None,
        };
        silent(&known, sql);
        let empty = Catalog::default();
        silent(
            &Known {
                catalog: Some(&empty),
                ..known
            },
            sql,
        );
    }
    let touched = |script: &str| Touched::of(script, &dialect().split(script), dialect());
    for (script, sql) in [
        ("create table missing (a int)", wrong[0]),
        ("create temp table missing as select 1", wrong[0]),
        ("select 1 as a into missing", wrong[0]),
        ("create schema missing", wrong[1]),
        ("alter table orders add missing int", wrong[2]),
        ("create function missing(int) returns int", wrong[3]),
        ("do $$ begin end $$", wrong[0]),
        ("call something()", wrong[2]),
        ("set search_path = a", wrong[0]),
        ("select set_config('search_path', 'a', false)", wrong[3]),
        ("set role somebody", wrong[0]),
        ("create extension anything", wrong[3]),
        ("\\i other.sql", wrong[0]),
    ] {
        let known = Known {
            catalog: Some(&catalog),
            search_path: Some(&path()),
            touched: &touched(script),
            server: None,
        };
        silent(&known, sql);
    }
    let known = Known {
        catalog: Some(&catalog),
        search_path: None,
        touched: &nothing,
        server: None,
    };
    silent(&known, wrong[0]);
    silent(&known, wrong[3]);
    let unread = ["pg_catalog", "unread", "public"].map(str::to_owned);
    let known = Known {
        search_path: Some(&unread),
        ..known
    };
    silent(&known, wrong[0]);
    for sql in [
        "select * from unread.anything where a = 1",
        "select a from unread.anything, orders",
        "select :column from orders where id = :id and ${filter}",
        "select a from orders, lateral unknown_syntax for the parser",
        "\\d orders",
        "",
        ";",
    ] {
        assert_eq!(problems(sql), [], "{sql}");
    }
}

/// Half-typed text of any kind must neither panic nor take long.
#[test]
fn survives_anything() {
    let sql = "with a (x) as (select o.id, sum(\"é\") from orders o where 'ü' = $1 group by 1) \
               insert into customers select x::text[1], (select 'a' || $$b$$) from a, a b;";
    for (start, _) in sql.char_indices() {
        for (end, _) in sql.char_indices().filter(|(end, _)| *end >= start) {
            for problem in problems(&sql[start..end]) {
                assert!(sql[start..end].get(problem.range).is_some());
            }
        }
    }
    let deep = format!("select {}1{}", "(".repeat(20_000), ")".repeat(20_000));
    problems(&deep);
    problems(&format!("select 1{}", " + 1".repeat(50_000)));
    problems(&format!("select 1 where true{}", " or true".repeat(50_000)));
    problems(&"select 1 union ".repeat(20_000));
}

#[test]
fn closest_names() {
    let names = ["orders", "order_items", "customers", "Orders"];
    assert_eq!(closest("ordres", names), ["Orders", "orders"]);
    assert_eq!(closest("orderitems", names), ["order_items"]);
    assert_eq!(closest("x", names), [""; 0]);
}
