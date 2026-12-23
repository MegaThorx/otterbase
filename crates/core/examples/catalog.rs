//! Measures reading the catalog of a database with 10,000 tables, which it
//! creates in the schema `many_tables` if they aren't there yet.
use std::time::Instant;

use otterbase_core::{
    ConnectionProfile, Core, QueryEvent,
    catalog::{Introspect, Schemas},
    ddl::Options,
    parse_url,
};

const TABLES: usize = 10_000;

fn main() {
    let url = std::env::var("OTTERBASE_TEST_URL").expect("set OTTERBASE_TEST_URL");
    let core = Core::new().unwrap();
    let (params, credentials) = parse_url(&url).unwrap();
    let profile = ConnectionProfile::new(params);
    let connection = core.open(&profile, credentials).recv_blocking();
    let connection = connection.unwrap().unwrap();

    let read = |schemas: Schemas, definitions| {
        let what = Introspect {
            schemas,
            definitions,
            ..Introspect::default()
        };
        connection
            .introspect(what)
            .recv_blocking()
            .unwrap()
            .unwrap()
    };
    if read(Schemas::None, false).schema("many_tables").is_none() {
        println!("creating {TABLES} tables …");
        let mut sql = "create schema many_tables;".to_owned();
        for ix in 0..TABLES {
            sql.push_str(&format!(
                "create table many_tables.t{ix} (id int primary key, a text not null, \
                 b numeric(10,2) default 0, c timestamptz default now(), d jsonb, e text, \
                 f int references many_tables.t{}, g bool, h uuid, i text[]);",
                ix / 2
            ));
        }
        let query = connection.metadata().execute(&sql, 1);
        let events = query.events();
        while let Ok(event) = events.recv_blocking() {
            if let QueryEvent::Failed(error) = event {
                panic!("{error}");
            }
        }
    }
    for definitions in [false, false, true] {
        let log = core.log().subscribe();
        let started = Instant::now();
        let catalog = read(Schemas::User, definitions);
        let elapsed = started.elapsed();
        let tables: usize = catalog.schemas.iter().map(|s| s.relations.len()).sum();
        let on_server: std::time::Duration = std::iter::from_fn(|| log.try_recv().ok())
            .map(|entry| entry.elapsed)
            .sum();
        let with = if definitions { " with definitions" } else { "" };
        println!("{tables} relations{with} in {elapsed:.0?}, of which queries {on_server:.0?}");
        if definitions {
            let started = Instant::now();
            let ddl = connection.dialect().ddl().unwrap();
            let script = ddl.create_all(&catalog, Options::default()).to_string();
            println!(
                "{} KB of DDL in {:.0?}",
                script.len() / 1024,
                started.elapsed()
            );
        }
    }
}
