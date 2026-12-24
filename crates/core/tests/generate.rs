//! Made-up rows in real tables.

mod common;

use common::{fetch, open, run};
use otterbase_core::{
    Connection, Session,
    catalog::ObjectName,
    transfer::{ColumnPlan, ErrorKind, Generate, Generator, Running},
};

fn session(connection: &Connection) -> Session {
    connection.open_session().recv_blocking().unwrap().unwrap()
}

fn propose(connection: &Connection, table: &str, rows: u64) -> Generate {
    let (schema, name) = table.split_once('.').unwrap();
    let (connection, table) = (connection.clone(), ObjectName::new(schema, name));
    let job = Running::start(move |control| Generate::propose(&connection, &table, rows, control));
    job.result_blocking().unwrap().0
}

fn text(session: &Session, sql: &str) -> String {
    let rows = fetch(session, sql).unwrap();
    rows.iter().next().unwrap().string(0).unwrap()
}

fn plan<'a>(job: &'a mut Generate, column: &str) -> &'a mut ColumnPlan {
    let mut plans = job.columns.iter_mut();
    plans.find(|plan| plan.column == column).unwrap()
}

#[test]
fn fills_a_shop() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists generate_shop cascade; create schema generate_shop; \
         set search_path to generate_shop; \
         create type mood as enum ('happy', 'sad'); \
         create table customers (id int primary key, first_name varchar(30) not null, \
         last_name text not null, email varchar(40) unique not null, country char(2), \
         rating smallint check (rating between 1 and 5), mood mood, born date, \
         tier text check (tier in ('gold', 'silver')), token uuid, meta jsonb, tags text[], \
         ip inet, hash bytea, span interval, code char(3) check (code ~ '^[A-Z]{3}$')); \
         create table products (sku varchar(12) primary key, name text, \
         price numeric(6,2) not null check (price > 0), slot int unique check (slot > 10), \
         made timestamptz default now(), twice numeric generated always as (price * 2) stored); \
         create table orders (id bigint generated always as identity primary key, \
         customer_id int not null references customers, parent bigint references orders, \
         at time not null); \
         create table lines (order_id bigint references orders, sku text references products, \
         quantity int not null, primary key (order_id, sku)); \
         create table notes (customer int, email text, foreign key (customer) \
         references customers (id))",
    );
    for (table, rows) in [
        ("customers", 3000),
        ("products", 200),
        ("orders", 5000),
        ("lines", 20_000),
        ("notes", 100),
    ] {
        let name = format!("generate_shop.{table}");
        let job = propose(&connection, &name, rows);
        let written = job.clone().start(connection.clone()).result_blocking();
        assert_eq!(
            written.unwrap_or_else(|e| panic!("{table}: {e}\n{job:#?}")),
            rows
        );
        let count = text(&session, &format!("select count(*) from {name}"));
        assert_eq!(count, rows.to_string());
    }
    // Names go with their addresses, also across case and accents.
    let fits = "select count(*) from generate_shop.customers \
                where first_name !~ '[^A-Za-z]' and email not like lower(first_name) || '.%'";
    assert_eq!(text(&session, fits), "0");
    let nulls = "select count(*) between 200 and 400 from generate_shop.customers \
                 where rating is null";
    assert_eq!(text(&session, nulls), "t");

    // The next rows don't collide with those that are there.
    let mut more = propose(&connection, "generate_shop.customers", 10);
    plan(&mut more, "email").generator = Generator::Pattern("[a-z]{12}".into());
    more.start(connection.clone()).result_blocking().unwrap();
    run(&session, "drop schema generate_shop cascade");
}

#[test]
fn the_same_seed_makes_the_same_rows() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists generate_seed cascade; create schema generate_seed; \
         create table generate_seed.t (id int primary key, name text, digit int unique, \
         at timestamp)",
    );
    let mut job = propose(&connection, "generate_seed.t", 50);
    plan(&mut job, "digit").generator = Generator::Pattern("[1-9][0-9]".into());
    let preview = {
        let (job, connection) = (job.clone(), connection.clone());
        Running::start(move |control| job.preview(&connection, 50, control))
    };
    let (names, preview) = preview.result_blocking().unwrap();
    assert_eq!(names, ["id", "name", "digit", "at"]);
    job.truncate = true;
    let rows = "select id::text, name, digit::text, at::text from generate_seed.t order by t.id";
    for _ in 0..2 {
        job.clone()
            .start(connection.clone())
            .result_blocking()
            .unwrap();
        let found = fetch(&session, rows).unwrap();
        let found: Vec<Vec<_>> = found
            .iter()
            .map(|row| (0..4).map(|ix| row.string(ix)).collect())
            .collect();
        assert_eq!(found, preview);
    }
    job.seed += 1;
    job.clone()
        .start(connection.clone())
        .result_blocking()
        .unwrap();
    assert_ne!(
        fetch(&session, rows)
            .unwrap()
            .iter()
            .next()
            .unwrap()
            .string(1),
        preview[0][1]
    );

    // Not enough values, found out before and after the start.
    plan(&mut job, "digit").generator = Generator::OneOf(vec!["1".into(), "2".into()]);
    plan(&mut job, "digit").nulls = 0;
    let error = job
        .clone()
        .start(connection.clone())
        .result_blocking()
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Data);
    assert!(error.message.contains("only 2 different values"), "{error}");
    plan(&mut job, "digit").generator = Generator::Pattern("[0-9]".into());
    let error = job.start(connection.clone()).result_blocking().unwrap_err();
    assert!(error.message.contains("after 10 rows"), "{error}");
    let count = text(&session, "select count(*) from generate_seed.t");
    assert_eq!(count, "50", "what was there is back");
    run(&session, "drop schema generate_seed cascade");
}

#[test]
fn an_empty_table_can_not_be_referred_to() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = session(&connection);
    run(
        &session,
        "drop schema if exists generate_empty cascade; create schema generate_empty; \
         create table generate_empty.a (id int primary key); \
         create table generate_empty.b (a int not null references generate_empty.a)",
    );
    let job = propose(&connection, "generate_empty.b", 5);
    let error = job.start(connection.clone()).result_blocking().unwrap_err();
    assert!(error.message.contains("Fill it first"), "{error}");
    run(&session, "drop schema generate_empty cascade");
}
