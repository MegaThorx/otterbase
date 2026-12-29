use std::sync::Arc;

use super::*;
use crate::{
    catalog::{
        Column, DataType, DataTypeKind, ForeignKey, ObjectName, Relation, RelationKind, Routine,
        RoutineKind, Schema,
    },
    postgres::PostgresDialect,
};

fn relation(name: &str, columns: &str, keys: &[(&str, &str)]) -> Relation {
    Relation {
        name: name.into(),
        columns: columns
            .split(' ')
            .map(|name| Column {
                name: name.into(),
                type_name: "text".into(),
                ..Column::default()
            })
            .collect(),
        foreign_keys: keys
            .iter()
            .map(|(column, table)| ForeignKey {
                name: format!("{name}_{column}_fkey"),
                columns: vec![(*column).into()],
                references: ObjectName::new("public", *table),
                referenced_columns: vec!["id".into()],
                ..ForeignKey::default()
            })
            .collect(),
        ..Relation::default()
    }
}

fn catalog() -> Catalog {
    let routine = |name: &str, arguments: &str, returns: &str, kind| Routine {
        name: name.into(),
        arguments: arguments.into(),
        returns: Some(returns.into()),
        kind,
        ..Routine::default()
    };
    let mut view = relation("order_totals", "order_id total", &[]);
    view.kind = RelationKind::View;
    let mut schemas = vec![
        Schema {
            name: "pg_catalog".into(),
            system: true,
            relations: vec![relation("pg_class", "oid relname", &[])],
            routines: vec![
                routine("count", "", "bigint", RoutineKind::Aggregate),
                routine("count", "\"any\"", "bigint", RoutineKind::Aggregate),
                routine(
                    "generate_series",
                    "integer, integer",
                    "SETOF integer",
                    RoutineKind::Function,
                ),
                routine("lower", "text", "text", RoutineKind::Function),
                routine("now", "", "timestamp with time zone", RoutineKind::Function),
            ],
            ..Schema::default()
        },
        Schema {
            name: "public".into(),
            relations: vec![
                relation("Mixed Case", "id Name select", &[]),
                relation("customers", "id name email", &[]),
                relation(
                    "order_items",
                    "id order_id amount",
                    &[("order_id", "orders")],
                ),
                view,
                relation(
                    "orders",
                    "id customer_id status",
                    &[("customer_id", "customers")],
                ),
            ],
            types: vec![DataType {
                name: "order_status".into(),
                kind: DataTypeKind::Enum,
                labels: vec!["open".into(), "paid".into()],
                ..DataType::default()
            }],
            ..Schema::default()
        },
        Schema {
            name: "stock".into(),
            relations: vec![relation("shelves", "id room", &[])],
            ..Schema::default()
        },
    ];
    for schema in &mut schemas {
        schema.loaded = true;
    }
    Catalog {
        schemas: schemas.into_iter().map(Arc::new).collect(),
        server: None,
    }
}

/// The cursor stands at `|`.
fn at_cursor(sql: &str) -> Completions {
    let offset = sql.find('|').unwrap();
    let sql = sql.replacen('|', "", 1);
    let found = complete(&Request {
        sql: &sql,
        offset,
        dialect: &PostgresDialect,
        catalog: &catalog(),
        search_path: &["pg_catalog".into(), "public".into()],
        keywords: KeywordCase::Keep,
        aliases: true,
    });
    assert!(found.range.start <= offset && offset <= found.range.end);
    assert!(sql.get(found.range.clone()).is_some());
    found
}

fn inserts(sql: &str) -> Vec<String> {
    let items = at_cursor(sql).items.into_iter();
    items.map(|item| item.insert).collect()
}

/// The first suggestions are these.
#[track_caller]
fn check(sql: &str, expected: &[&str]) {
    let found = inserts(sql);
    let first: Vec<&str> = found
        .iter()
        .take(expected.len())
        .map(String::as_str)
        .collect();
    assert_eq!(first, expected, "{sql}\n{found:?}");
}

#[track_caller]
fn check_has(sql: &str, expected: &[&str], missing: &[&str]) {
    let found = inserts(sql);
    for name in expected {
        assert!(
            found.iter().any(|other| other == name),
            "{sql}: no {name} in {found:?}"
        );
    }
    for name in missing {
        assert!(
            !found.iter().any(|other| other == name),
            "{sql}: {name} in {found:?}"
        );
    }
}

#[test]
fn statements() {
    check("sel|", &["select"]);
    check("SEL|", &["SELECT"]);
    check("select 1; ins|", &["insert into"]);
    check("with a as (sel|", &["select"]);
    check("ci|", &["create index"]);
    assert!(at_cursor("select 1;\n|").at_start);
    assert!(!at_cursor("select |").at_start);
}

#[test]
fn tables() {
    check("select * from cus|", &["customers c"]);
    check("select * from oi|", &["order_items oi"]);
    check(
        "select * from orders o join order_i|",
        &["order_items oi on oi.order_id = o.id", "order_items oi"],
    );
    check("select * from she|", &["stock.shelves s"]);
    check("select * from stock.|", &["shelves s"]);
    check("select * from mixed|", &["\"Mixed Case\" mc"]);
    check("select * from \"mix|\"", &["\"Mixed Case\" mc"]);
    check("select * from cust| c", &["customers"]);
    check("select * from orders o, or|", &["orders o2"]);
    check("insert into cus|", &["customers"]);
    check("update cus|", &["customers"]);
    check("drop table if exists cus|", &["customers"]);
    check("create index on cus|", &["customers"]);
    check("select * from pg_cl|", &["pg_class pc"]);
    check("select * from gener|", &["generate_series()"]);
    check("with recent as (select 1) select * from rec|", &["recent"]);
    check("select * from sto|", &["stock."]);
}

#[test]
fn columns() {
    check("select na| from customers", &["name"]);
    check("select c.| from customers c", &["id", "name", "email"]);
    check("select * from customers c where c.em|", &["email"]);
    check("select customers.na|", &["name"]);
    check("select public.customers.na| from customers", &["name"]);
    check(
        "select i| from customers c join orders o on true",
        &["c.id", "o.id"],
    );
    check("select sel| from \"Mixed Case\"", &["\"select\""]);
    check("select \"na| from \"Mixed Case\"", &["\"Name\""]);
    check(
        "select s.| from (select id as a, status from orders) s",
        &["a", "status"],
    );
    check(
        "with r as (select email from customers) select em| from r",
        &["email"],
    );
    check(
        "select 1 from orders o where exists (select 1 from customers where id = o.cu|)",
        &["customer_id"],
    );
    check(
        "select status as state from orders order by sta|",
        &["state", "status"],
    );
    check(
        "select 1 from orders where status = 'a' and cus|",
        &["customer_id"],
    );
    // Of the statement the cursor is in.
    check(
        "select * from orders; select em| from customers; select * from orders",
        &["email"],
    );
    check("select 1; select * from cus|;", &["customers c"]);
    check("select 1; select |;", &[]);
    check("select em|\n\nfrom customers", &["email"]);
}

#[test]
fn changes() {
    check(
        "insert into customers (|",
        &["id, name, email", "id", "name", "email"],
    );
    check(
        "insert into customers (id, |) values (1)",
        &["name", "email", "id"],
    );
    check("update customers set |", &["id", "name", "email"]);
    check("update customers set name = 'x', e|", &["email"]);
    check("update customers set name = em|", &["email"]);
    check(
        "insert into customers (id) values (1) on conflict (i|",
        &["id"],
    );
    check(
        "insert into customers (id) values (1) on conflict (id) do update set name = excluded.na|",
        &["name"],
    );
    check("insert into customers (id) |", &["values", "select"]);
    check("delete from customers where em|", &["email"]);
    check("delete from customers |", &["set", "using", "where"]);
    check("alter table customers drop column em|", &["email"]);
}

#[test]
fn joins() {
    check(
        "select * from orders o join customers c on |",
        &["c.id = o.customer_id"],
    );
    check(
        "select * from customers c join orders o on |",
        &["o.customer_id = c.id"],
    );
    check(
        "SELECT * FROM customers c JOIN orders o ON o.cu|",
        &["customer_id"],
    );
    check(
        "select * from order_items join order_totals on |",
        &["order_totals.order_id = order_items.order_id"],
    );
    check(
        "select * from order_items join order_totals using (|",
        &["order_id"],
    );
    check(
        "select * from orders o join |",
        &["customers c on c.id = o.customer_id"],
    );
}

#[test]
fn functions() {
    check("select low|", &["lower()"]);
    check("select low|(name) from customers", &["lower"]);
    let item = at_cursor("select cou|").items.remove(0);
    assert_eq!((item.insert.as_str(), item.cursor), ("count()", Some(6)));
    assert_eq!(item.detail, "() → bigint  +1");
    let item = at_cursor("select no|")
        .items
        .into_iter()
        .find(|item| item.label == "now");
    assert_eq!(item.unwrap().cursor, None);
}

#[test]
fn types() {
    check("select a::int|", &["integer", "interval"]);
    check("select cast(a as order_|", &["order_status"]);
    check("create table t (a tex|", &["text"]);
}

#[test]
fn keywords() {
    check("select a fr|", &["from"]);
    check("select * from customers wh|", &["where"]);
    check("select * from customers c l|", &["left join", "limit"]);
    check("select * from customers where a = 1 o|", &["or"]);
    check(
        "select * from customers where a i|",
        &["in", "is null", "is not null"],
    );
    check("select * from customers order by a de|", &["desc"]);
    check("select * from customers group by a hav|", &["having"]);
    check("select sum(a) over (par|", &["partition by"]);
    check_has(
        "select * from customers where a = 1 g|",
        &["group by"],
        &["name"],
    );
}

#[test]
fn silent_where_nothing_can_be_completed() {
    for sql in [
        "select 'fro|'",
        "select 'fro|",
        "-- fro|",
        "select /* a| */ 1",
        "select 12|",
        "select :na|",
        "select ${na|",
        "select $1|",
        "select $$ sel|",
        "select \"a\"|",
    ] {
        assert_eq!(inserts(sql), [""; 0], "{sql}");
    }
}

#[test]
fn text_of_several_bytes() {
    let sql = "select 'é🦦', na| from customers";
    let found = at_cursor(sql);
    assert_eq!(&sql[found.range], "na");
    check("select 'é🦦', é| from customers", &[]);
}

#[test]
fn every_cut_of_a_text_is_handled() {
    let sql = "with a (x) as (select \"é🦦\".id, 'x' from customers c join orders o on c.id = o.customer_id \
               where c.name::text = :p) insert into orders (id) select ${q}, count(*) from a; update \
               orders set status = 'a' -- c";
    for (at, _) in sql.char_indices() {
        inserts(&format!("{}|", &sql[..at]));
        inserts(&format!("{}|{}", &sql[..at], &sql[at..]));
        inserts(&format!("|{}", &sql[at..]));
    }
}

#[test]
fn the_body_of_a_routine_is_sql_too() {
    let head = "create function f() returns int language plpgsql as $$\nbegin\n";
    let has = |sql: &str, label: &str| {
        let found = at_cursor(sql);
        found.items.iter().any(|item| item.label == label)
    };
    let plain = "select * from order_totals where |";
    assert!(has(plain, "total"));
    for body in [
        plain.to_owned(),
        format!("x := 1;\n{plain}"),
        format!("if a then {plain}; end if;"),
        format!("return query {plain}"),
        "for r in select * from order_totals where | loop".into(),
    ] {
        assert!(has(&format!("{head}{body}\nend $$;"), "total"), "{body}");
    }
    assert!(has(&format!("{head}|\nend $$;"), "select"));
    // Neither an ordinary string nor what comes after a body.
    assert!(!has("select '$ from order_totals where |'", "total"));
    let cased = "create function f() as $f$ select case when 1=1 then | end from order_totals $f$";
    assert!(has(cased, "total"));
}

#[test]
fn an_open_quote_is_closed_by_what_opened_it() {
    let labels = |id: &str, sql: &str| {
        let found = complete(&Request {
            sql,
            offset: sql.len(),
            dialect: crate::driver::by_id(id).unwrap().dialect(),
            catalog: &catalog(),
            search_path: &["public".into()],
            keywords: KeywordCase::Keep,
            aliases: false,
        });
        let labels = found.items.into_iter().map(|item| item.label);
        labels.collect::<Vec<_>>()
    };
    // SQLite has three kinds of quotes, and each needs its own end.
    for open in ["\"", "`", "["] {
        let found = labels("sqlite", &format!("select * from {open}cust"));
        assert_eq!(found, ["customers"], "{open}");
    }
    // Quotes that nothing closes.
    for id in ["postgres", "mysql", "sqlite"] {
        for sql in ["select [x'", "select \"a`", "select `a\"", "select [a\"`"] {
            labels(id, sql);
        }
    }
}
