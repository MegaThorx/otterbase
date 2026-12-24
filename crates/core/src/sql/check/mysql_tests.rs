//! What is found on MySQL and MariaDB, and how it is said. That nothing else
//! is found is up to `tests/mysql/checking.rs`.

use std::{collections::HashSet, sync::Arc};

use super::{ProblemKind::*, *};
use crate::{
    ServerInfo,
    catalog::{Column, Constraint, ConstraintKind, Relation, Routine, RoutineKind, Schema},
    driver,
};

fn dialect() -> &'static dyn Dialect {
    driver::by_id("mysql").unwrap().dialect()
}

fn catalog() -> Catalog {
    let table = |name: &str, columns: &[&str]| Relation {
        name: name.into(),
        columns: { columns.iter() }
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
    Catalog {
        schemas: vec![
            schema(
                "shop",
                vec![
                    table("customers", &["id", "name"]),
                    table("orders", &["id", "customer_id", "total", "userId"]),
                ],
                vec![
                    routine("add_tax", RoutineKind::Function),
                    routine("clean", RoutineKind::Procedure),
                ],
            ),
            schema("stock", vec![table("prices", &["id", "amount"])], vec![]),
        ],
        server: None,
    }
}

fn judged(sql: &str, exact: bool, touched: &Touched) -> Vec<Problem> {
    let server = ServerInfo {
        exact_table_names: exact,
        full_grouping: true,
        ..ServerInfo::default()
    };
    let known = Known {
        catalog: Some(&catalog()),
        search_path: Some(&["shop".into()]),
        touched,
        server: Some(&server),
    };
    check(sql, dialect(), &known, &HashSet::new())
}

fn problems(sql: &str) -> Vec<Problem> {
    judged(sql, true, &Touched::default())
}

/// The only problem: what it marks, what it says, and the text after the first
/// fix.
#[track_caller]
fn finds(sql: &str, kind: ProblemKind, marked: &str, message: &str, fixed: &str) {
    let found = problems(sql);
    let [problem] = found.as_slice() else {
        panic!("{sql}: {found:#?}");
    };
    assert_eq!(problem.kind, kind, "{sql}");
    assert_eq!(&sql[problem.range.clone()], marked, "{sql}");
    assert_eq!(problem.message, message, "{sql}");
    let first = problem.fixes.first().map(|fix| {
        let mut text = sql.to_owned();
        for (range, new) in fix.edits.iter().rev() {
            text.replace_range(range.clone(), new);
        }
        text
    });
    assert_eq!(first.as_deref().unwrap_or_default(), fixed, "{sql}");
}

#[test]
fn unknown_names() {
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
        "select * from stock.prices",
    );
    finds(
        "select `nmae` from customers",
        UnknownColumn,
        "`nmae`",
        "There is no column “nmae”.",
        "select name from customers",
    );
    finds(
        "update orders o set o.totl = 1 where o.id = 1",
        UnknownColumn,
        "totl",
        "“o” has no column “totl”.",
        "update orders o set o.total = 1 where o.id = 1",
    );
    finds(
        "delete c from orders o join customers x on x.id = o.customer_id",
        UnknownAlias,
        "c",
        "There is no table “c” here.",
        "",
    );
    finds(
        "select id from customers where lowr(name) = 'a'",
        UnknownFunction,
        "lowr",
        "There is no function “lowr”.",
        "select id from customers where lower(name) = 'a'",
    );
}

#[test]
fn case_counts_where_the_server_says_so() {
    let nothing = Touched::default();
    assert!(judged("select ID, UserID from orders", true, &nothing).is_empty());
    assert!(judged("select O.id from Orders o", false, &nothing).is_empty());
    let found = judged("select id from Orders", true, &nothing);
    assert_eq!(found[0].kind, UnknownTable);
    let found = judged("select O.id from orders o", true, &nothing);
    assert_eq!(found[0].kind, UnknownAlias);
}

#[test]
fn changes_without_a_condition() {
    let sql = "update orders set total = 0";
    let found = problems(sql);
    assert_eq!(found[0].kind, MissingWhere, "{found:#?}");
    for fine in [
        "update orders set total = 0 limit 5",
        "delete from orders where id = 1",
        "delete o from orders o join customers c on c.id = o.customer_id",
    ] {
        assert!(problems(fine).is_empty(), "{fine}");
    }
    assert_eq!(problems("delete from orders")[0].kind, MissingWhere);
}

#[test]
fn numbers_of_values() {
    let found = problems("insert into customers values (1)");
    let message = "The table has 2 columns, but there is 1 value.";
    assert_eq!(found[0].message, message);
    let found = problems("insert into customers (id, name) values (1, 'a'), (2)");
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(problems("insert into customers () values ()").is_empty());
}

#[test]
fn columns_outside_of_group_by() {
    let found = problems("select customer_id, total, count(*) from orders group by customer_id");
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].kind.check(), Check::Grouping);
    let by_key = "select id, total, count(*) from orders group by id";
    assert!(problems(by_key).is_empty());
}

#[test]
fn scripts_can_change_what_counts() {
    let judge = |script: &str, sql: &str| {
        let touched = Touched::of(script, &dialect().split(script), dialect());
        judged(sql, true, &touched).len()
    };
    let wrong = "select nme from customers";
    let loose = "select customer_id, total, count(*) from orders group by customer_id";
    assert_eq!(judge("select 1", wrong), 1);
    assert_eq!(judge("use shop", wrong), 1);
    assert_eq!(judge("use stock", wrong), 0);
    assert_eq!(judge("create table customers (nme int)", wrong), 0);
    assert_eq!(
        judge("/*!40000 create table customers (nme int) */", wrong),
        0
    );
    assert_eq!(judge("create table CUSTOMERS (nme int)", wrong), 0);
    assert_eq!(judge("call clean()", wrong), 0);
    assert_eq!(judge("set sql_mode = ''", loose), 0);
    assert_eq!(judge("set sql_mode = ''", wrong), 1);
    assert_eq!(judge("set sql_mode = 'ANSI_QUOTES'", wrong), 0);
    assert_eq!(judge("set @@session.sql_mode = @old", wrong), 0);
    assert_eq!(judge("select 1", loose), 1);
}

#[test]
fn syntax() {
    for (sql, marked) in [
        ("select id, from customers", ","),
        ("selct * from customers", "selct"),
        ("select (id from customers", "("),
    ] {
        let found = problems(sql);
        assert!(!found.is_empty(), "{sql}");
        assert_eq!(found[0].kind.check(), Check::Syntax, "{sql}: {found:#?}");
        assert_eq!(&sql[found[0].range.clone()], marked, "{sql}");
    }
    // What a comment for some servers holds isn't clear.
    assert!(problems("select id, /*!80000 name */ from customers").is_empty());
}
