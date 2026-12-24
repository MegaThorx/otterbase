//! Names change everywhere at once, although neither server helps with it.

use otterbase_core::{
    Connection,
    catalog::*,
    ddl::{ApplyError, ChangeOptions, apply},
    rename::Naming,
};

use crate::{
    common::{block_on, fetch, run},
    each,
    server::{Server, cell},
};

const FIXTURE: &str = "
create table orders (id int primary key auto_increment, customer int, total int, note varchar(50),
  twice int generated always as (total * 2) virtual, key by_total (total),
  constraint some check (total >= 0));
create table items (id int primary key, order_id int,
  constraint of_order foreign key (order_id) references orders (id));
create table log (what varchar(100), total int);
create view big as select id, total from orders where total > 5;
create view bigger as select b.id, o.total as sum from big b join orders o on o.id = b.id;
create function total_of(which int) returns int reads sql data
  comment 'reads orders'
  return (select o.total from orders o where o.id = which);
delimiter //
create procedure fill(in orders int, out total int)
begin
  declare i int default 0;
  -- orders
  while i < orders do
    insert into orders (customer, total) values (i, i * 10);
    set i = i + 1;
  end while;
  select sum(o.total) into total from orders as o;
  set @said = 'orders';
  if exists (select 1 from orders where orders.total > 5) then
    update orders set note = 'big', orders.customer = 7 where orders.total > 5;
  else
    truncate table orders;
  end if;
end//
create function deep(n int) returns int reads sql data
begin
  if n = 0 then return total_of(1); end if;
  return total_of(n) + (select count(*) from big);
end//
create procedure total_of() begin call fill(1, @x); select total_of(1); end//
create trigger watched after insert on orders for each row
begin
  insert into log (what, total) values ('new', new.total);
  if new.total > (select max(total) from orders) then
    insert into log (what) values ('orders');
  end if;
end//
create trigger counted after insert on items for each row
  update orders set total = total + 1 where id = new.order_id//
create event tidy on schedule every 1 day disable comment 'orders' do
  delete from orders where total < 0//
delimiter ;
insert into orders (customer, total) values (1, 10), (2, 20);
";

fn object(server: &Server, kind: ObjectKind, name: &str) -> ObjectRef {
    let database = cell(&server.session, "select database()");
    ObjectRef::new(kind, ObjectName::new(database, name))
}

fn table(server: &Server, name: &str) -> ObjectRef {
    object(server, ObjectKind::Relation(RelationKind::Table), name)
}

fn read(connection: &Connection, object: &ObjectRef) -> Naming {
    let naming = connection.naming(object, Vec::new()).recv_blocking();
    naming.unwrap().unwrap()
}

/// The server has the last word about names that weren't read.
fn is_taken(connection: &Connection, object: &ObjectRef, new: &str) -> bool {
    let naming = read(connection, object);
    let chosen = vec![Vec::new(); naming.texts.len()];
    let ddl = connection.ddl().unwrap();
    let plan = naming.plan(
        connection.dialect(),
        ddl,
        object,
        new,
        &chosen,
        &ChangeOptions::default(),
    );
    plan.is_err()
}

/// Renames with all that is certain, as somebody does who just says yes.
fn rename(connection: &Connection, object: &ObjectRef, new: &str) -> Result<String, ApplyError> {
    let naming = read(connection, object);
    let chosen = naming.texts.iter().map(|text| {
        let places = text.places.iter().map(|place| place.is_certain);
        places.collect::<Vec<_>>()
    });
    let chosen: Vec<_> = chosen.collect();
    let ddl = connection.ddl().unwrap();
    let options = ChangeOptions {
        major: connection.server().major,
        ..ChangeOptions::default()
    };
    let plan = naming
        .plan(connection.dialect(), ddl, object, new, &chosen, &options)
        .unwrap();
    let sql = plan.to_string();
    block_on(apply(connection, plan, naming.baseline).finish())?;
    Ok(sql)
}

/// Where the name still stands: the object, the line, and whether it's certain.
fn found(connection: &Connection, object: &ObjectRef) -> Vec<(String, String, bool)> {
    let texts = read(connection, object).texts.into_iter();
    let all = texts.flat_map(|text| {
        let object = text.object;
        let name = object.detail.clone().filter(|_| object.kind.is_part());
        let name = name.unwrap_or(object.name.name);
        let places = text.places.into_iter();
        places.map(move |place| (name.clone(), place.text, place.is_certain))
    });
    all.collect()
}

/// Uses everything there is.
fn works(server: &Server, orders: &str, total: &str) {
    let session = &server.session;
    run(
        session,
        &format!("delete from items; delete from {orders}; truncate table log"),
    );
    run(
        session,
        &format!("insert into {orders} (id, customer, {total}) values (1, 1, 10)"),
    );
    assert_eq!(
        cell(session, "select count(*) from log where total = 10"),
        "1"
    );
    run(session, "insert into items values (1, 1)");
    assert_eq!(
        cell(session, &format!("select {total} from {orders}")),
        "11"
    );
    assert_eq!(cell(session, "select total from big"), "11");
    assert_eq!(cell(session, "select sum from bigger"), "11");
    run(session, "call fill(3, @sum)");
    assert_eq!(cell(session, "select @sum"), "41");
    assert_eq!(cell(session, "select @said"), "orders");
    let changed = format!("select count(*) from {orders} where note = 'big' and customer = 7");
    assert_eq!(cell(session, &changed), "3");
    assert_eq!(
        cell(session, &format!("select twice from {orders} where id = 1")),
        "22"
    );
}

#[test]
fn tables_take_everything_along() {
    each("renaming", |server| {
        let connection = server.open(|_| ());
        run(&server.session, FIXTURE);
        let orders = table(server, "orders");
        let before = found(&connection, &orders);
        let unsure: Vec<_> = before.iter().filter(|one| !one.2).collect();
        // Not the comments, nor the argument of that name.
        for (name, line, _) in &unsure {
            assert!(
                line.contains("orders'") || line.contains("< orders"),
                "{name}: {line}"
            );
        }
        assert!(!before.iter().any(|(_, line, _)| line.starts_with("--")));
        let sql = rename(&connection, &orders, "sales 2").unwrap();
        // Whether the texts are taken is known before anything changes.
        if !server.is_maria {
            let trial = sql.find("otterbase fill").unwrap();
            assert!(trial < sql.find("RENAME TABLE").unwrap(), "{sql}");
        }
        works(server, "`sales 2`", "total");
        assert_eq!(cell(&server.session, "select total_of(1)"), "11");
        let sales = table(server, "sales 2");
        let count = |all: &[(String, String, bool)]| all.iter().filter(|one| one.2).count();
        assert_eq!(count(&found(&connection, &sales)), count(&before));
        assert!(found(&connection, &orders).iter().all(|one| !one.2));
        // And back again.
        rename(&connection, &sales, "orders").unwrap();
        works(server, "orders", "total");
        let after = found(&connection, &orders);
        assert_eq!(after, before);
    });
}

#[test]
fn columns_take_everything_along() {
    each("renaming_columns", |server| {
        let connection = server.open(|_| ());
        run(&server.session, FIXTURE);
        let total = object(server, ObjectKind::Column, "orders").with_detail("total");
        let all = found(&connection, &total);
        // An argument comes before the column, and `log` has one as well.
        for (name, line, is_certain) in &all {
            if name == "fill" && line.contains("insert") || line.contains("into log") {
                assert!(
                    !is_certain || line.contains("insert into orders"),
                    "{name}: {line}"
                );
            }
        }
        rename(&connection, &total, "amount").unwrap();
        run(
            &server.session,
            "drop procedure fill; delimiter //
             create procedure fill(in orders int, out total int) begin
             update orders set note = 'big', customer = 7; set @said = 'orders';
             insert into orders (customer, amount, note) values (7, 10, 'big'), (7, 20, 'big');
             select sum(amount) into total from orders; end//",
        );
        works(server, "orders", "amount");
        assert_eq!(cell(&server.session, "select total_of(1)"), "11");
    });
}

#[test]
fn views_routines_and_events() {
    each("renaming_others", |server| {
        let connection = server.open(|_| ());
        run(&server.session, FIXTURE);
        let view = object(server, ObjectKind::Relation(RelationKind::View), "big");
        rename(&connection, &view, "Large").unwrap();
        assert_eq!(cell(&server.session, "select max(sum) from bigger"), "20");
        assert_eq!(cell(&server.session, "select deep(1)"), "12");
        let function = object(
            server,
            ObjectKind::Routine(RoutineKind::Function),
            "total_of",
        );
        rename(&connection, &function.with_detail("int"), "sum_of").unwrap();
        assert_eq!(cell(&server.session, "select deep(0)"), "10");
        assert_eq!(cell(&server.session, "select sum_of(2)"), "20");
        // The procedure has the same name and only calls the function.
        run(&server.session, "call total_of()");
        let procedure = object(server, ObjectKind::Routine(RoutineKind::Procedure), "fill");
        let signature = "int, int";
        rename(&connection, &procedure.with_detail(signature), "refill").unwrap();
        run(&server.session, "call total_of()");
        let event = object(server, ObjectKind::Event, "tidy");
        rename(&connection, &event, "clean").unwrap();
        let events = "select group_concat(event_name) from information_schema.events \
                      where event_schema = database()";
        assert_eq!(cell(&server.session, events), "clean");
    });
}

/// Routines of other databases, and rights, which stay behind otherwise.
#[test]
fn others_and_their_rights() {
    each("renaming_rights", |server| {
        let connection = server.open(|_| ());
        let database = cell(&server.session, "select database()");
        let user = "'otter_renaming'@'%'";
        run(
            &server.session,
            &format!(
                "drop user if exists {user}; create user {user};
                 drop database if exists otter_renaming_next; create database otter_renaming_next;
                 create table a (id int, x int); insert into a values (1, 7);
                 grant select, insert on a to {user}; grant update (x) on a to {user};
                 create table otter_renaming_next.a (id int);
                 insert into otter_renaming_next.a values (3);
                 create function otter_renaming_next.f() returns int reads sql data
                 return (select max(x) from {database}.a) + (select max(id) from a);"
            ),
        );
        rename(&connection, &table(server, "a"), "b").unwrap();
        assert_eq!(
            cell(&server.session, "select otter_renaming_next.f()"),
            "10"
        );
        let grants = fetch(&server.session, &format!("show grants for {user}")).unwrap();
        let grants: Vec<_> = grants.iter().map(|row| row.text(0).to_owned()).collect();
        let own = grants.iter().find(|line| line.contains("`b`"));
        let own = own.unwrap_or_else(|| panic!("{grants:?}"));
        for right in ["SELECT", "INSERT", "UPDATE (`x`)"] {
            assert!(own.contains(right), "{own}");
        }
        let undo = format!("drop user {user}; drop database otter_renaming_next");
        run(&server.session, &undo);
    });
}

#[test]
fn nothing_happens_if_something_is_in_the_way() {
    each("renaming_failures", |server| {
        let connection = server.open(|_| ());
        run(&server.session, FIXTURE);
        let orders = table(server, "orders");
        // Nothing makes room for it.
        assert!(is_taken(&connection, &orders, "items"));
        let naming = read(&connection, &orders);
        run(&server.session, "create table late (id int)");
        assert!(is_taken(&connection, &orders, "late"));
        let chosen = vec![Vec::new(); naming.texts.len()];
        let ddl = connection.ddl().unwrap();
        let options = ChangeOptions::default();
        let dialect = connection.dialect();
        let plan = naming.plan(dialect, ddl, &orders, "late", &chosen, &options);
        let work = apply(&connection, plan.unwrap(), naming.baseline);
        let error = block_on(work.finish()).unwrap_err();
        let ApplyError::Failed { applied, .. } = error else {
            panic!("{error:?}");
        };
        let tables = "select count(*) from information_schema.tables \
                      where table_schema = database() and table_name = 'orders'";
        assert_eq!(cell(&server.session, tables), "1");
        // At most the trials have run.
        assert!(applied <= 10, "{applied}");
        let left = "select count(*) from information_schema.routines \
                    where routine_schema = database() and routine_name like 'otterbase%'";
        assert_eq!(cell(&server.session, left), "0");
        works(server, "orders", "total");

        // Somebody writes a routine that uses it before the rename runs.
        let naming = read(&connection, &orders);
        let chosen = vec![vec![true]; naming.texts.len()];
        let ddl = connection.ddl().unwrap();
        let options = ChangeOptions::default();
        let plan = naming
            .plan(
                connection.dialect(),
                ddl,
                &orders,
                "sales",
                &chosen,
                &options,
            )
            .unwrap();
        run(
            &server.session,
            "create function late() returns int reads sql data \
             return (select count(*) from orders)",
        );
        let result = block_on(apply(&connection, plan, naming.baseline).finish());
        assert!(matches!(result, Err(ApplyError::Changed(_))), "{result:?}");
        works(server, "orders", "total");
    });
}
