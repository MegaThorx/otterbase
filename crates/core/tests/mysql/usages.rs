use otterbase_core::{Connection, catalog::*};

use crate::{common::run, each};

const FIXTURE: &str = "
create table customers (id int primary key, name varchar(50), story longtext, `na``me` int,
  shout varchar(60) generated always as (upper(name)) virtual, key by_name (name),
  constraint named check (name <> ''), constraint positive check (id > 0));
create table orders (id int primary key, customer int, parent int,
  constraint buyer foreign key (customer) references customers (id),
  constraint above foreign key (parent) references orders (id));
create function shout(word varchar(50)) returns varchar(50) deterministic return upper(word);
create view names as select shout(name) as name from customers;
create view more as select name from names;
delimiter //
create function count_all(a int, b varchar(5)) returns int reads sql data
begin
  -- customers
  /* customers */
  return (select count(name) from customers) + (select 1 from other.customers);
end//
create procedure shout() begin select shout('customers'); end//
create trigger tidy before insert on customers for each row
begin
  set new.name = trim(new.name);
end//
create event nightly on schedule every 1 day disable do
begin
  delete from `Customers` where id = 1;
end//
delimiter ;
insert into customers (id, name, story) with recursive n (i) as (select 1 union all select i + 1 from n
  where i < 900) select i, md5(i), repeat(md5(i), 400) from n;
create table parted (a int, b varchar(20), key by_b (b)) partition by hash (a) partitions 3;
insert into parted select id, name from customers where length(name) < 0;
analyze table customers, parted;
";

fn find(connection: &Connection, object: ObjectRef) -> Vec<String> {
    let usages = connection.usages(&object).recv_blocking().unwrap();
    let usages = usages.unwrap().into_iter().map(|usage| {
        let object = usage.object;
        let name = format!("{} {}", object.kind.label(), object.name.name);
        let detail = object.detail.filter(|detail| !detail.is_empty());
        let name = detail.map_or(name.clone(), |detail| format!("{name}.{detail}"));
        match usage.evidence {
            Evidence::Dependency => name,
            Evidence::Text { line, .. } => format!("{name} line {line}"),
        }
    });
    usages.collect()
}

#[test]
fn finds_usages() {
    each("usages", |server| {
        let connection = server.open(|_| {});
        run(&server.session, FIXTURE);
        let named = |kind, name: &str| ObjectRef::new(kind, ObjectName::new("otter_usages", name));
        let table = ObjectKind::Relation(RelationKind::Table);
        let find = |object| find(&connection, object);
        let int = if server.is_maria { "int(11)" } else { "int" };
        let count_all = format!("function count_all.{int}, varchar(5) line 4");

        // Elsewhere, only names with this schema count.
        let elsewhere = "create database otter_usages_2; use otter_usages_2; \
             create function f() returns int reads sql data return (select 1 from customers); \
             create function g() returns int reads sql data \
             return (select 1 from otter_usages.customers); \
             create view v as select id from otter_usages.customers; \
             create procedure p() select 'analyze table otter_usages_2.customers, customers'; \
             create procedure q() select 'analyze table `otter_usages`.`customers`'; \
             use otter_usages";
        run(&server.session, "drop database if exists otter_usages_2");
        run(&server.session, elsewhere);
        let found = find(named(table, "customers"));
        let other = connection
            .usages(&named(table, "customers"))
            .recv_blocking()
            .unwrap();
        let other = other.unwrap();
        run(&server.session, "drop database otter_usages_2");
        let is_other = |usage: &&Usage| usage.object.name.schema == "otter_usages_2";
        assert_eq!(other.iter().filter(is_other).count(), 3, "{other:?}");
        let mut expected = vec![
            "foreign key orders.buyer",
            "view names",
            "view v",
            &count_all,
            // It could be SQL that is put together, as here it isn't.
            "procedure shout line 1",
            "function g line 1",
            "procedure q line 1",
        ];
        // Only where names of tables aren't told apart by their case.
        if found.iter().any(|name| name.starts_with("event")) {
            expected.push("event nightly line 2");
        }
        assert_eq!(found, expected);

        assert_eq!(find(named(table, "orders")), ["foreign key orders.above"]);
        let view = ObjectKind::Relation(RelationKind::View);
        assert_eq!(find(named(view, "names")), ["view more"]);
        let function = ObjectKind::Routine(RoutineKind::Function);
        assert_eq!(
            find(named(function, "shout").with_detail("varchar(50)")),
            ["view names", "procedure shout line 1"]
        );
        let column = |name: &str| named(ObjectKind::Column, "customers").with_detail(name);
        assert_eq!(
            find(column("name")),
            [
                "constraint customers.named",
                "index customers.by_name",
                "column customers.shout",
                "view names line 1",
                &count_all,
                "trigger customers.tidy line 2",
            ]
        );
        let found = find(column("id"));
        let expected = [
            "foreign key orders.buyer",
            "constraint customers.positive",
            "index customers.PRIMARY",
        ];
        assert_eq!(found[..3], expected);
        assert!(find(column("na`me")).is_empty());
        assert!(find(named(ObjectKind::Event, "nightly")).is_empty());

        if server.is_maria {
            let sql = "create sequence numbers; \
                       create table counted (n bigint default (nextval(numbers)))";
            run(&server.session, sql);
            let sequence = named(ObjectKind::Sequence, "numbers");
            assert_eq!(find(sequence), ["column counted.n"]);
        }

        let sizes = connection.sizes("otter_usages", None);
        let sizes = sizes.recv_blocking().unwrap().unwrap();
        let names: Vec<_> = sizes.iter().map(|size| size.name.as_str()).collect();
        let tables = ["counted", "customers", "orders", "parted"];
        assert_eq!(names, tables[usize::from(!server.is_maria)..]);
        let customers_at = usize::from(server.is_maria);
        let customers = &sizes[customers_at];
        assert!(customers.table > 900 * 32 * 400, "{customers:?}");
        assert!(customers.estimated_rows.unwrap() > 100 && customers.toast.is_none());
        let index = &customers.index_sizes[..];
        assert_eq!((index.len(), index[0].name.as_str()), (1, "by_name"));
        assert_eq!(index[0].bytes, customers.indexes);
        let parted = sizes.last().unwrap();
        assert_eq!(parted.kind, RelationKind::PartitionedTable);
        assert_eq!(parted.index_sizes.len(), 1);
        assert!(parted.index_sizes[0].bytes >= 3 * 16384);
        let one = connection.sizes("otter_usages", Some("customers"));
        assert_eq!(
            one.recv_blocking().unwrap().unwrap()[..],
            sizes[customers_at..=customers_at]
        );
    });
}
