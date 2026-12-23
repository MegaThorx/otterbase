//! Measures completion with 10,000 tables of ten columns and as many
//! functions as Postgres has. Needs no database. Fails if it takes too long.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use otterbase_core::{
    catalog::{Catalog, Column, ForeignKey, ObjectName, Relation, Routine, Schema},
    driver,
    sql::{
        complete::{Request, complete},
        format::KeywordCase,
    },
};

const TABLES: usize = 10_000;
const LIMIT: Duration = Duration::from_millis(50);

fn main() {
    let catalog = catalog();
    let dialect = driver::by_id("postgres").unwrap().dialect();
    // A text as long as a big migration, with the cursor in the middle.
    let filler =
        "select a, b from t where c = 'text' and d in (1, 2, 3); -- comment\n".repeat(5_000);
    let mut slowest = Duration::ZERO;
    for typed in [
        "select * from |",
        "select * from t",
        "select * from customer_or",
        "select * from customer_orders_00077 c join |",
        "select * from customer_orders_00077 c join customer_orders_00038 o on |",
        "select | from customer_orders_00077 c",
        "select c.| from customer_orders_00077 c",
        "select a",
        "select l",
        "x",
    ] {
        for (size, around) in [("short", ""), ("long", filler.as_str())] {
            let typed_offset = typed.find('|').unwrap_or(typed.len());
            let sql = format!("{around}{};\n{around}", typed.replace('|', ""));
            let request = Request {
                sql: &sql,
                offset: around.len() + typed_offset,
                dialect,
                catalog: &catalog,
                search_path: &["pg_catalog".into(), "public".into()],
                keywords: KeywordCase::Keep,
                aliases: true,
            };
            let mut items = 0;
            let mut times: Vec<Duration> = (0..20)
                .map(|_| {
                    let started = Instant::now();
                    items = complete(&request).items.len();
                    started.elapsed()
                })
                .collect();
            times.sort();
            slowest = slowest.max(times[18]);
            println!("{:>9.2?}  {size:5}  {items:3} items  {typed}", times[18]);
        }
    }
    println!("slowest {slowest:.2?}, limit {LIMIT:?}");
    assert!(slowest < LIMIT, "completion is too slow");
}

fn catalog() -> Catalog {
    let relations = (0..TABLES).map(|ix| Relation {
        name: format!("customer_orders_{ix:05}"),
        columns: (0..10)
            .map(|column| Column {
                name: format!("column_{column}"),
                type_name: "text".into(),
                ..Column::default()
            })
            .collect(),
        foreign_keys: vec![ForeignKey {
            columns: vec!["column_1".into()],
            references: ObjectName::new("public", format!("customer_orders_{:05}", ix / 2)),
            referenced_columns: vec!["column_0".into()],
            ..ForeignKey::default()
        }],
        ..Relation::default()
    });
    let routines = (0..3_000).map(|ix| Routine {
        name: format!("function_{ix:05}"),
        arguments: "text, integer".into(),
        returns: Some("text".into()),
        ..Routine::default()
    });
    let schema = |name: &str| Schema {
        name: name.into(),
        loaded: true,
        ..Schema::default()
    };
    Catalog {
        schemas: vec![
            Arc::new(Schema {
                routines: routines.collect(),
                system: true,
                ..schema("pg_catalog")
            }),
            Arc::new(Schema {
                relations: relations.collect(),
                ..schema("public")
            }),
        ],
        server: None,
    }
}
