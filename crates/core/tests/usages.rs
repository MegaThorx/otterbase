//! Where objects are used, and how much space they take.

mod common;

use common::{open, run};
use otterbase_core::catalog::*;

const FIXTURE: &str = "
drop schema if exists usages cascade;
drop schema if exists usages_other cascade;
create schema usages;
create type usages.mood as enum ('good');
create domain usages.word as text;
create sequence usages.counter;
create table usages.customers (id int primary key, name text, story text, feeling usages.mood,
  feelings usages.mood[], number int default nextval('usages.counter'), check (id > 0));
create index by_name on usages.customers (name);
create table usages.orders (id int primary key, customer int references usages.customers,
  parent int references usages.orders);
create view usages.names as select name from usages.customers;
create view usages.more as select name from usages.names;
create function usages.touch() returns trigger language plpgsql as 'begin return new; end';
create trigger touch before insert on usages.orders for each row execute function usages.touch();
create policy mine on usages.orders using (exists (select from usages.customers));
create function usages.count_all() returns int language plpgsql as $$
begin
  -- customers
  execute 'select from customers';
  return (select count(name) from usages.customers) + (select 1 from other.customers);
end $$;
create schema usages_other;
create table usages_other.orders (id int);
create function usages_other.refresh() returns void language plpgsql as $$
begin
  execute 'analyze usages_other.orders';
  perform 1 from usages_other.orders;
end $$;
create function usages.greet(usages.customers) returns usages.word language sql as 'select ''hi''';
create table usages.parts (day date, note text) partition by range (day);
create table usages.part_1 partition of usages.parts for values from ('2020-01-01') to ('2021-01-01');
create table usages.part_2 partition of usages.parts for values from ('2021-01-01') to ('2022-01-01');
create index on usages.parts (day);
insert into usages.parts select '2020-01-01'::date + ix % 700, repeat(md5(ix::text), 1)
  from generate_series(1, 5000) ix;
insert into usages.customers (id, story)
  select 1, string_agg(md5(ix::text), '') from generate_series(1, 5000) ix;
";

#[test]
fn finds_usages_and_sizes() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    run(connection.metadata(), FIXTURE);
    let find = |kind, name: &str, detail: Option<&str>| -> Vec<String> {
        let mut object = ObjectRef::new(kind, ObjectName::new("usages", name));
        object.detail = detail.map(str::to_owned);
        let usages = connection.usages(&object).recv_blocking().unwrap();
        // Functions of others who use this server can name the same things.
        let ours = usages.unwrap().into_iter();
        let ours = ours.filter(|usage| usage.object.name.schema == "usages");
        let usages = ours.map(|usage| {
            let object = usage.object;
            let name = format!("{} {}", object.kind.label(), object.name.name);
            let detail = object.detail.filter(|_| object.kind.is_part());
            let name = detail.map_or(name.clone(), |detail| format!("{name}.{detail}"));
            match usage.evidence {
                Evidence::Dependency => name,
                Evidence::Text { line, .. } => format!("{name} line {line}"),
            }
        });
        usages.collect()
    };
    let table = ObjectKind::Relation(RelationKind::Table);
    let function = ObjectKind::Routine(RoutineKind::Function);

    assert_eq!(
        find(table, "customers", None),
        [
            "foreign key orders.orders_customer_fkey",
            "policy orders.mine",
            "view names",
            "function greet",
            "function count_all line 4",
            "function count_all line 5",
        ]
    );
    // Of its own parts, only what refers to the table itself counts.
    assert_eq!(
        find(table, "orders", None),
        ["foreign key orders.orders_parent_fkey"]
    );
    assert_eq!(
        find(ObjectKind::Column, "customers", Some("name")),
        [
            "index customers.by_name",
            "view names",
            "function count_all line 5"
        ]
    );
    assert_eq!(
        find(ObjectKind::Column, "customers", Some("id")),
        [
            "constraint customers.customers_id_check",
            "constraint customers.customers_pkey",
            "foreign key orders.orders_customer_fkey",
        ]
    );
    assert_eq!(
        find(ObjectKind::Relation(RelationKind::View), "names", None),
        ["view more"]
    );
    assert_eq!(
        find(ObjectKind::Sequence, "counter", None),
        ["column customers.number"]
    );
    assert_eq!(
        find(ObjectKind::Type(DataTypeKind::Enum), "mood", None),
        ["column customers.feeling", "column customers.feelings"]
    );
    assert_eq!(
        find(ObjectKind::Type(DataTypeKind::Domain), "word", None),
        ["function greet"]
    );
    assert_eq!(find(function, "touch", Some("")), ["trigger orders.touch"]);
    assert_eq!(
        find(
            ObjectKind::Relation(RelationKind::PartitionedTable),
            "parts",
            None
        ),
        ["table part_1", "table part_2"]
    );
    assert!(find(ObjectKind::Role, "postgres", None).is_empty());

    let sizes = connection
        .sizes("usages", None)
        .recv_blocking()
        .unwrap()
        .unwrap();
    let names: Vec<_> = sizes.iter().map(|size| size.name.as_str()).collect();
    assert_eq!(names, ["customers", "orders", "part_1", "part_2", "parts"]);
    let customers = &sizes[0];
    assert!(customers.toast > Some(customers.table) && customers.estimated_rows.is_none());
    assert_eq!(
        customers
            .index_sizes
            .iter()
            .map(|index| index.bytes)
            .sum::<u64>(),
        customers.indexes
    );
    assert!(sizes[2].table > 100_000 && sizes[2].index_sizes.len() == 1);
    assert_eq!(sizes[4].total(), sizes[2].total() + sizes[3].total());
    assert_eq!(sizes[4].index_sizes[0].bytes, sizes[4].indexes);
    let one = connection.sizes("usages", Some("parts"));
    assert_eq!(one.recv_blocking().unwrap().unwrap(), sizes[4..]);
    run(
        connection.metadata(),
        "drop schema usages, usages_other cascade",
    );
}
