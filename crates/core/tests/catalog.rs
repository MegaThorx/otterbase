//! Reading the catalog of a real server.

mod common;

use common::{connect, open, run};
use otterbase_core::{TypeCategory, catalog::*};

const SCHEMA: &str = r#"
drop schema if exists "Shop's" cascade;
create schema "Shop's";
comment on schema "Shop's" is 'Everything we sell';
set search_path = "Shop's";
create type mood as enum ('good', 'so, so', 'say "no"');
create domain price as numeric(10,2) not null default 0 check (value >= 0);
create type address as (street text, "house no" int4);
create table customers (
    id int generated always as identity primary key,
    name text not null collate "C",
    "lower" text generated always as (lower(name)) stored,
    feeling mood default 'good',
    unique (name) deferrable initially deferred
);
comment on column customers.name is 'Who';
create table orders (
    dropped int,
    customer int not null references customers on delete cascade on update restrict,
    day date not null,
    total price,
    legacy serial,
    check (day > '2000-01-01')
) partition by range (day);
alter table orders drop column dropped;
create table orders_2026 partition of orders for values from ('2026-01-01') to ('2027-01-01');
create index orders_day on orders_2026 (day, (total * 2)) include (customer);
create view totals as select customer, sum(total) from orders group by 1;
create materialized view days as select day from orders;
create function touch() returns trigger language plpgsql as 'begin return new; end';
create function add(a int, b int default 1) returns int language sql return a + b;
create function add(a text) returns text language sql as 'select a';
create procedure noop() language sql as '';
create trigger touch before update on customers for each row execute function touch();
alter table customers disable trigger touch;
alter table customers enable row level security;
create policy mine on customers for select to public using (name = current_user);
create sequence counter as int8 increment 5 minvalue 5 cycle;
insert into customers (name) select 'c' || i from generate_series(1, 50) i;
analyze customers;
"#;

#[test]
fn reads_every_kind_of_object() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    run(&session, SCHEMA);
    let what = Introspect {
        server_objects: true,
        definitions: true,
        ..Introspect::schema("Shop's")
    };
    let catalog = connection
        .introspect(what)
        .recv_blocking()
        .unwrap()
        .unwrap();

    let names: Vec<_> = catalog.schemas.iter().map(|schema| &schema.name).collect();
    assert!(names.is_sorted() && names.iter().any(|name| *name == "pg_catalog"));
    let public = catalog.schema("public").unwrap();
    assert!(!public.loaded && !public.system);
    assert!(catalog.schema("pg_catalog").unwrap().system);
    let shop = catalog.schema("Shop's").unwrap();
    assert!(shop.loaded);
    assert_eq!(shop.comment.as_deref(), Some("Everything we sell"));

    let customers = shop.relation("customers").unwrap();
    assert_eq!(customers.kind, RelationKind::Table);
    assert_eq!(customers.estimated_rows, Some(50));
    assert_eq!(customers.primary_key().unwrap().columns, ["id"]);
    assert_eq!(
        customers.column("id").unwrap().generated,
        Generated::IdentityAlways
    );
    let name = customers.column("name").unwrap();
    assert!(!name.nullable && name.collation.as_deref() == Some("\"C\""));
    assert_eq!(name.comment.as_deref(), Some("Who"));
    assert_eq!(name.category, TypeCategory::Text);
    assert_eq!(
        customers.column("lower").unwrap().generated,
        Generated::Stored("lower(name)".into())
    );
    let feeling = customers.column("feeling").unwrap();
    assert_eq!(feeling.type_name, "\"Shop's\".mood");
    assert_eq!(feeling.category, TypeCategory::Enum);
    assert!(feeling.default.as_ref().unwrap().starts_with("'good'"));
    let unique = &customers
        .constraints
        .iter()
        .find(|constraint| constraint.kind == ConstraintKind::Unique)
        .unwrap();
    assert!(unique.deferrable && unique.initially_deferred && unique.validated);
    assert_eq!(customers.constraints.len(), 2, "not null isn't listed");
    let trigger = &customers.triggers[0];
    assert_eq!(trigger.function, ObjectName::new("Shop's", "touch"));
    assert!(!trigger.enabled);
    assert!(customers.row_security);
    let policy = &customers.policies[0];
    assert_eq!(
        (policy.name.as_str(), policy.command.as_str()),
        ("mine", "SELECT")
    );
    assert_eq!(policy.roles, ["public"]);
    assert!(policy.using.is_some() && policy.check.is_none());

    let orders = shop.relation("orders").unwrap();
    assert_eq!(orders.kind, RelationKind::PartitionedTable);
    assert_eq!(orders.partition_key.as_deref(), Some("RANGE (day)"));
    let numbers: Vec<_> = orders.columns.iter().map(|column| column.number).collect();
    assert_eq!(numbers, [2, 3, 4, 5]);
    // A domain counts as what it is based on.
    assert_eq!(
        orders.column("total").unwrap().category,
        TypeCategory::Number
    );
    let key = &orders.foreign_keys[0];
    assert_eq!(key.references, ObjectName::new("Shop's", "customers"));
    assert_eq!(
        (&key.columns[0], &key.referenced_columns[0]),
        (&"customer".into(), &"id".into())
    );
    assert_eq!(key.on_delete, ForeignKeyAction::Cascade);
    assert_eq!(key.on_update, ForeignKeyAction::Restrict);
    let partition = shop.partitions(orders).next().unwrap();
    assert_eq!(partition.name, "orders_2026");
    let bound = &partition.partition_of.as_ref().unwrap().bound;
    assert!(bound.starts_with("FOR VALUES FROM"));
    let index = &partition.indexes[0];
    assert_eq!(index.columns, [Some("day".to_owned()), None]);
    assert_eq!(
        (index.included[0].as_str(), index.method.as_str()),
        ("customer", "btree")
    );
    assert!(index.definition.starts_with("CREATE INDEX") && index.valid);

    let totals = shop.relation("totals").unwrap();
    assert_eq!(totals.kind, RelationKind::View);
    assert!(totals.definition.as_ref().unwrap().contains("sum("));
    assert_eq!(
        shop.relation("days").unwrap().kind,
        RelationKind::MaterializedView
    );

    let routines: Vec<_> = shop
        .routines
        .iter()
        .map(|routine| {
            (
                routine.name.as_str(),
                routine.signature.as_str(),
                routine.kind,
            )
        })
        .collect();
    assert_eq!(
        routines,
        [
            ("add", "integer, integer", RoutineKind::Function),
            ("add", "text", RoutineKind::Function),
            ("noop", "", RoutineKind::Procedure),
            ("touch", "", RoutineKind::Function),
        ]
    );
    assert_eq!(shop.routines[0].arguments, "a integer, b integer DEFAULT 1");
    assert!(
        shop.routines[0]
            .definition
            .as_ref()
            .unwrap()
            .contains("RETURN")
    );

    let sequence = |name: &str| shop.sequences.iter().find(|s| s.name == name).unwrap();
    let counter = sequence("counter");
    assert_eq!(
        (counter.increment, counter.min, counter.cycles),
        (5, 5, true)
    );
    assert_eq!(counter.owned_by, None);
    assert_eq!(
        sequence("orders_legacy_seq").owned_by,
        Some((ObjectName::new("Shop's", "orders"), "legacy".to_owned()))
    );

    let ty = |name: &str| shop.types.iter().find(|ty| ty.name == name).unwrap();
    assert_eq!(shop.types.len(), 3, "{:?}", shop.types);
    assert_eq!(ty("mood").labels, ["good", "so, so", "say \"no\""]);
    assert_eq!(ty("address").fields[1].name, "house no");
    let price = ty("price").domain.as_ref().unwrap();
    assert_eq!(price.base_type, "numeric(10,2)");
    assert!(!price.nullable && price.checks[0].1.contains("VALUE >= "));

    let server = catalog.server.as_ref().unwrap();
    assert!(server.databases.iter().any(|db| db.name == "postgres"));
    assert!(server.extensions.iter().any(|e| e.name == "plpgsql"));
    let postgres = server
        .roles
        .iter()
        .find(|role| role.name == "postgres")
        .unwrap();
    assert!(postgres.superuser && postgres.can_login && postgres.connection_limit.is_none());

    // The numbers in a result lead back to the catalog.
    let (schema, relation) = catalog.relation_by_id(customers.id).unwrap();
    assert_eq!(
        (&schema.name, &relation.name),
        (&"Shop's".into(), &"customers".into())
    );
    run(&session, "drop schema \"Shop's\" cascade");
}

#[test]
fn lists_schemas_without_reading_them() {
    let Some((core, connection)) = open(|_| {}) else {
        return;
    };
    let log = core.log().subscribe();
    let catalog = connection
        .introspect(Introspect::default())
        .recv_blocking()
        .unwrap()
        .unwrap();
    assert!(catalog.schemas.iter().all(|schema| !schema.loaded));
    assert!(catalog.schema("public").is_some() && catalog.server.is_none());
    assert_eq!(log.len(), 2);
}

#[test]
fn waits_a_while_for_what_is_locked() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let (_other, session) = connect().unwrap();
    run(
        &session,
        "drop schema if exists catalog_locked cascade; create schema catalog_locked; \
         create table catalog_locked.t (a int); \
         create view catalog_locked.v as select a from catalog_locked.t",
    );
    run(
        &session,
        "begin; lock table catalog_locked.t, catalog_locked.v",
    );
    let read = || {
        connection.introspect(Introspect {
            schemas: Schemas::Named(vec!["catalog_locked".to_owned()]),
            definitions: true,
            ..Introspect::default()
        })
    };
    let error = read().recv_blocking().unwrap().unwrap_err();
    assert_eq!(error.code.as_deref(), Some("55P03"));
    assert!(error.message.contains("not committed"), "{error:?}");
    let waiting = read();
    std::thread::sleep(std::time::Duration::from_millis(700));
    run(&session, "rollback");
    let catalog = waiting.recv_blocking().unwrap().unwrap();
    let schema = catalog.schema("catalog_locked").unwrap();
    assert_eq!(schema.relations.len(), 2);
    run(&session, "drop schema catalog_locked cascade");
}

/// Reading must not fail because somebody else drops a table meanwhile.
#[test]
fn reads_while_others_create_and_drop() {
    let Some((_core, connection)) = open(|_| {}) else {
        return;
    };
    let names: Vec<_> = (0..2).map(|ix| format!("come_and_go_{ix}")).collect();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for ix in 0..2 {
            let done = &done;
            scope.spawn(move || {
                let (_core, session) = connect().unwrap();
                let schema = format!("come_and_go_{ix}");
                let drop = format!("drop schema if exists {schema} cascade");
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    run(&session, &drop);
                    run(
                        &session,
                        &format!(
                            "create schema {schema}; \
                             create table {schema}.t (id serial primary key, a text default 'x'); \
                             create index on {schema}.t (lower(a)); \
                             create view {schema}.v as select * from {schema}.t",
                        ),
                    );
                }
                run(&session, &drop);
            });
        }
        let results: Vec<_> = (0..60)
            .map(|ix| {
                let what = Introspect {
                    // Another test keeps something locked.
                    schemas: Schemas::Named(names.clone()),
                    definitions: ix % 2 == 0,
                    ..Introspect::default()
                };
                connection.introspect(what).recv_blocking().unwrap()
            })
            .collect();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        for result in results {
            assert!(result.is_ok(), "{:?}", result.err());
        }
    });
}
