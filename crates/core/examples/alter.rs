//! Measures opening a table for changes and comparing whole schemas, with
//! 5,000 tables that all refer to the first one. It creates them in the schema
//! `many_links` if they aren't there yet.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use otterbase_core::{
    ConnectionProfile, Core, QueryEvent,
    catalog::*,
    ddl::{Change, ChangeOptions, Plan, Renames, TableDesign, same_objects},
    parse_url,
};

const TABLES: usize = 5_000;
const SCHEMA: &str = "many_links";

fn main() {
    let url = std::env::var("OTTERBASE_TEST_URL").expect("set OTTERBASE_TEST_URL");
    let core = Core::new().unwrap();
    let (params, credentials) = parse_url(&url).unwrap();
    let profile = ConnectionProfile::new(params);
    let connection = core.open(&profile, credentials).recv_blocking();
    let connection = connection.unwrap().unwrap();
    let ddl = connection.dialect().ddl().unwrap();
    let read = |what: Introspect| {
        let read = connection.introspect(what).recv_blocking();
        read.unwrap().unwrap()
    };
    if read(Introspect::default()).schema(SCHEMA).is_none() {
        println!("creating {TABLES} tables …");
        let mut sql = format!("create schema {SCHEMA};");
        for ix in 0..TABLES {
            sql.push_str(&format!(
                "create table {SCHEMA}.t{ix} (id int primary key, a text not null, \
                 b numeric(10,2) default 0 check (b >= 0), c timestamptz default now(), d jsonb, \
                 e text, f int references {SCHEMA}.t0, g bool, h uuid, i text[]); \
                 create index on {SCHEMA}.t{ix} (f);"
            ));
            if ix % 10 == 0 {
                sql.push_str(&format!(
                    "create view {SCHEMA}.v{ix} as select t.id, t.a, o.b from {SCHEMA}.t{ix} t \
                     join {SCHEMA}.t0 o on o.id = t.f;"
                ));
            }
        }
        let query = connection.metadata().execute(&sql, 1);
        let events = query.events();
        while let Ok(event) = events.recv_blocking() {
            if let QueryEvent::Failed(error) = event {
                panic!("{error}");
            }
        }
    }
    let options = ChangeOptions {
        major: connection.server().major,
        ..ChangeOptions::default()
    };
    for (name, note) in [("t4999", "alone"), ("t0", "used by all others")] {
        let name = ObjectName::new(SCHEMA, name);
        let kind = ObjectKind::Relation(RelationKind::Table);
        let what = Introspect::with_dependents(&ObjectRef::new(kind, name.clone()));
        let (catalog, took) = time(|| Arc::new(read(what)));
        let relations: usize = catalog.schemas.iter().map(|s| s.relations.len()).sum();
        println!("{name}, {note}: read with {relations} relations in {took:.0?}");
        let again = read(Introspect::with_dependents(&ObjectRef::new(
            kind,
            name.clone(),
        )));
        let same = time(|| assert!(same_objects(&catalog, &again))).1;
        let dropped = time(|| drop(again)).1;
        println!("  compared with the same in {same:.0?}, dropped in {dropped:.0?}");
        let (mut design, took) = time(|| TableDesign::open(catalog, &name).unwrap());
        println!("  made a design in {took:.0?}");
        let same = time(|| assert!(!design.is_changed())).1;
        design.names[1] = "renamed".into();
        design.table.columns[0].type_name = "bigint".into();
        let changed = time(|| assert!(design.is_changed())).1;
        println!("  asked if it is changed in {same:.0?}, and changed {changed:.0?}");
        let copied = time(|| drop(design.clone())).1;
        let problems = time(|| assert!(design.problems().is_empty())).1;
        println!("  copied in {copied:.0?}, checked in {problems:.0?}");
        let (plan, took) = time(|| design.plan(ddl, &options).unwrap());
        println!("  planned {} steps in {took:.0?}", plan.steps.len());
    }

    let what = Introspect {
        schemas: Schemas::Named(vec![SCHEMA.into()]),
        definitions: true,
        ..Introspect::default()
    };
    let (now, took) = time(|| read(what));
    println!("all of the schema read in {took:.0?}");
    let mut wanted = now.clone();
    for schema in &mut wanted.schemas {
        let schema = Arc::make_mut(schema);
        for table in schema.relations.iter_mut().step_by(50) {
            table.comment = Some("New".into());
            if let Some(column) = table.columns.iter_mut().find(|column| column.name == "e") {
                column.type_name = "character varying(40)".into();
            }
        }
    }
    let empty = Catalog::default();
    for (title, from, to) in [
        ("no difference", &now, &now),
        ("every 50th changed", &now, &wanted),
        ("everything created", &empty, &now),
        ("everything dropped", &now, &empty),
    ] {
        let (plan, took): (Plan, _) = time(|| {
            let change = Change {
                from,
                to,
                renames: &Renames::default(),
                options: &options,
            };
            ddl.alter(change).unwrap()
        });
        println!("{title}: {} steps in {took:.0?}", plan.steps.len());
    }
}

fn time<T>(work: impl FnOnce() -> T) -> (T, Duration) {
    let started = Instant::now();
    let result = work();
    (result, started.elapsed())
}
