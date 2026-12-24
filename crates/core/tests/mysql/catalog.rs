use std::time::Instant;

use otterbase_core::{
    TypeCategory,
    catalog::{
        Catalog, ConstraintKind, ForeignKeyAction, Generated, Introspect, ObjectKind, ObjectName,
        ObjectRef, RelationKind, RoutineKind, Schemas,
    },
    sql::{
        complete::{Request, complete},
        format::KeywordCase,
    },
};

use crate::{
    Server,
    common::{events, run},
    each,
};

const SETUP: &str = r#"
create table customers (
    id int unsigned not null auto_increment primary key comment 'The number',
    name varchar(50) character set latin1 not null default 'it''s \\ me',
    email varchar(100) null,
    born date default null,
    price decimal(10, 2) default 1.50,
    flags bit(3) default b'101',
    settings json,
    changed timestamp not null default current_timestamp on update current_timestamp,
    full_name varchar(80) generated always as (concat(name, ' \'x\' ', email)) virtual,
    doubled decimal(12, 2) as (price * 2) stored,
    unique key email_key (email),
    key by_name (name(10), born),
    fulltext key words (name),
    constraint positive check (price > 0 and name <> 'it''s')
) comment 'Who buys';
create table `order lines` (
    order_id int not null, line int not null, customer int unsigned,
    primary key (order_id, line),
    constraint buyer foreign key (customer) references customers (id)
        on delete cascade on update set null
);
create table parted (a int not null, b int) partition by range (a)
    (partition p0 values less than (10), partition p1 values less than maxvalue);
create view buyers as select id, name from customers;
delimiter //
create trigger stamp before insert on customers for each row
begin set new.name = trim(new.name); set new.email = lower(new.email); end//
create function add_tax(price decimal(10,2), `rate%` int) returns decimal(10,2) deterministic
comment 'With tax' begin return price * (1 + `rate%` / 100); end//
create procedure cleanup(in days int, out gone int) modifies sql data
begin set gone = days; end//
create event nightly on schedule every 1 day starts '2030-01-01 00:00:00' disable
comment 'At night' do begin delete from parted where a = 1; end//
delimiter ;
insert into customers (name, email) values ('A', 'a@example.com'), ('B', null);
analyze table customers;
"#;

fn read(server: &Server, what: Introspect) -> Catalog {
    let connection = server.open(|_| {});
    connection
        .introspect(what)
        .recv_blocking()
        .unwrap()
        .unwrap()
}

#[test]
fn reads_every_kind_of_object() {
    each("catalog", |server| {
        run(&server.session, SETUP);
        if server.is_maria {
            run(
                &server.session,
                "create sequence numbers start with 5 increment by 2 cycle",
            );
        }
        let catalog = read(
            server,
            Introspect {
                schemas: Schemas::Named(vec!["otter_catalog".into()]),
                server_objects: true,
                dependents: false,
                mentions: false,
                definitions: true,
                only: None,
            },
        );
        let shop = catalog.schema("otter_catalog").unwrap();
        assert!(shop.loaded && !shop.system);
        assert!(catalog.schema("mysql").unwrap().system);
        assert!(!catalog.schema("mysql").unwrap().loaded);

        let customers = shop.relation("customers").unwrap();
        assert_eq!(customers.kind, RelationKind::Table);
        assert_eq!(customers.comment.as_deref(), Some("Who buys"));
        assert_eq!(customers.estimated_rows, Some(2));
        assert_eq!(customers.columns.len(), 10);
        let column = |name: &str| customers.column(name).unwrap();
        let id = column("id");
        assert_eq!((id.number, id.nullable), (1, false));
        assert!(id.type_name.starts_with("int") && id.type_name.ends_with(" unsigned"));
        assert_eq!(id.generated, Generated::IdentityByDefault);
        assert_eq!(id.comment.as_deref(), Some("The number"));
        assert!(
            column("name")
                .collation
                .as_ref()
                .unwrap()
                .starts_with("latin1")
        );
        assert_eq!(column("email").collation, None);
        assert_eq!(column("born").default, None);
        assert_eq!(column("price").default.as_deref(), Some("1.50"));
        assert_eq!(column("flags").default.as_deref(), Some("b'101'"));
        assert_eq!(column("settings").type_name, "json");
        assert_eq!(column("settings").category, TypeCategory::Json);
        let changed = column("changed").default.as_ref().unwrap().to_lowercase();
        assert!(changed.starts_with("current_timestamp"), "{changed}");
        assert!(
            changed.contains(" on update current_timestamp"),
            "{changed}"
        );
        assert!(
            matches!(&column("full_name").generated, Generated::Virtual(text)
            if text.contains(r"' \'x\' '"))
        );
        assert!(
            matches!(&column("doubled").generated, Generated::Stored(text)
            if text.contains("`price` * 2"))
        );

        // The defaults are SQL that means the same again.
        let default = column("name").default.as_ref().unwrap();
        let text = crate::cell(&server.session, &format!("select {default}"));
        assert_eq!(text, r"it's \ me");

        let constraint = |name: &str| {
            customers
                .constraints
                .iter()
                .find(|constraint| constraint.name == name)
                .unwrap()
        };
        assert_eq!(customers.primary_key().unwrap().columns, ["id"]);
        assert_eq!(constraint("email_key").kind, ConstraintKind::Unique);
        assert_eq!(constraint("email_key").columns, ["email"]);
        assert!(constraint("positive").definition.starts_with("CHECK ("));
        assert!(constraint("positive").definition.contains("`price` > 0"));
        assert_eq!(
            customers.constraints.len(),
            3,
            "{:?}",
            customers.constraints
        );
        let index = |name: &str| {
            customers
                .indexes
                .iter()
                .find(|index| index.name == name)
                .unwrap()
        };
        assert_eq!(customers.indexes.len(), 4);
        assert!(index("PRIMARY").primary && index("PRIMARY").unique);
        assert!(!index("by_name").unique && index("by_name").valid);
        assert_eq!(index("words").method, "fulltext");
        assert_eq!(
            index("by_name").definition,
            "CREATE INDEX `by_name` ON `otter_catalog`.`customers` (`name`(10), `born`) USING BTREE"
        );
        let trigger = &customers.triggers[0];
        assert_eq!(trigger.name, "stamp");

        let lines = shop.relation("order lines").unwrap();
        assert_eq!(lines.primary_key().unwrap().columns, ["order_id", "line"]);
        let buyer = &lines.foreign_keys[0];
        assert_eq!(buyer.name, "buyer");
        assert_eq!(buyer.columns, ["customer"]);
        assert_eq!(
            buyer.references,
            ObjectName::new("otter_catalog", "customers")
        );
        assert_eq!(buyer.referenced_columns, ["id"]);
        assert_eq!(buyer.on_delete, ForeignKeyAction::Cascade);
        assert_eq!(buyer.on_update, ForeignKeyAction::SetNull);

        let parted = shop.relation("parted").unwrap();
        assert_eq!(parted.kind, RelationKind::PartitionedTable);
        assert_eq!(parted.partition_key.as_deref(), Some("RANGE (`a`)"));

        let buyers = shop.relation("buyers").unwrap();
        assert_eq!(buyers.kind, RelationKind::View);
        assert_eq!((buyers.columns.len(), &buyers.comment), (2, &None));
        assert!(buyers.definition.as_ref().unwrap().starts_with("select"));

        assert_eq!(shop.routines.len(), 2);
        let tax = &shop.routines[0];
        assert_eq!(
            (tax.name.as_str(), tax.kind),
            ("add_tax", RoutineKind::Function)
        );
        assert_eq!(
            tax.arguments,
            "price decimal(10,2), `rate%` int"
                .replace("int", if server.is_maria { "int(11)" } else { "int" })
        );
        assert_eq!(tax.returns.as_deref(), Some("decimal(10,2)"));
        assert_eq!(tax.comment.as_deref(), Some("With tax"));
        let cleanup = &shop.routines[1];
        assert_eq!(cleanup.kind, RoutineKind::Procedure);
        assert!(cleanup.arguments.starts_with("IN days int"));
        assert!(cleanup.arguments.contains(", OUT gone int"));

        let nightly = &shop.events[0];
        assert_eq!(nightly.name, "nightly");
        assert!(!nightly.enabled);
        assert_eq!(nightly.schedule, "EVERY 1 DAY STARTS '2030-01-01 00:00:00'");
        if server.is_maria {
            let numbers = &shop.sequences[0];
            assert_eq!(
                (numbers.start, numbers.increment, numbers.cycles),
                (5, 2, true)
            );
        }
        assert!(shop.relation("numbers").is_none());

        let roles = &catalog.server.as_ref().unwrap().roles;
        let root = roles.iter().find(|role| role.name == "root@%").unwrap();
        assert!(root.superuser && root.can_login && root.connection_limit.is_none());

        // What is written down here creates the same again.
        for (kind, definition) in [
            ("trigger stamp", &trigger.definition),
            ("function add_tax", tax.definition.as_ref().unwrap()),
            ("procedure cleanup", cleanup.definition.as_ref().unwrap()),
            ("event nightly", &nightly.definition),
            ("index by_name on customers", &index("by_name").definition),
        ] {
            run(&server.session, &format!("drop {kind}; {definition}"));
        }
        let again = read(
            server,
            Introspect {
                schemas: Schemas::User,
                definitions: true,
                ..Introspect::default()
            },
        );
        let again = again.schema("otter_catalog").unwrap();
        assert_eq!(again.routines, shop.routines);
        assert_eq!(again.events, shop.events);
        assert_eq!(
            again.relation("customers").unwrap().triggers,
            customers.triggers
        );
        assert_eq!(
            again.relation("customers").unwrap().indexes,
            customers.indexes
        );
    });
}

#[test]
fn lists_databases_without_reading_them() {
    each("lists", |server| {
        let catalog = read(server, Introspect::default());
        assert!(catalog.schemas.iter().all(|schema| !schema.loaded));
        assert!(catalog.schema("otter_lists").is_some() && catalog.server.is_none());
    });
}

/// Names of the tables that are only half there.
fn torn(catalog: &Catalog) -> Vec<String> {
    let tables = catalog.schemas.iter().flat_map(|schema| {
        let tables = schema.relations.iter();
        tables.filter(|table| table.name == "come_and_go")
    });
    let torn = tables.filter(|table| (table.columns.len(), table.indexes.len()) != (2, 2));
    torn.map(|table| format!("{table:?}")).collect()
}

#[test]
fn reads_while_others_create_and_drop() {
    each("busy", |server| {
        let connection = server.open(|_| {});
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            for ix in 0..2 {
                let done = &done;
                scope.spawn(move || {
                    let connection = server.open(|_| {});
                    let session = connection.open_session().recv_blocking().unwrap().unwrap();
                    let schema = format!("otter_busy_{ix}");
                    let drop = format!("drop database if exists {schema}");
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        run(&session, &drop);
                        run(
                            &session,
                            &format!(
                                "create database {schema}; \
                                 create table {schema}.come_and_go (id int primary key, a int, \
                                 key by_a (a)); \
                                 create view {schema}.v as select * from {schema}.come_and_go; \
                                 create function {schema}.f(a int) returns int no sql return a",
                            ),
                        );
                        if server.is_maria {
                            run(&session, &format!("create sequence {schema}.s"));
                        }
                    }
                    run(&session, &drop);
                });
            }
            let results: Vec<_> = (0..60)
                .map(|ix| {
                    let what = Introspect {
                        schemas: Schemas::User,
                        definitions: ix % 2 == 0,
                        ..Introspect::default()
                    };
                    connection.introspect(what).recv_blocking().unwrap()
                })
                .collect();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            for result in results {
                let catalog = result.unwrap_or_else(|error| panic!("{error}"));
                let torn = torn(&catalog);
                assert!(torn.is_empty(), "{torn:?}");
            }
        });
    });
}

#[test]
fn reads_thousands_of_tables() {
    const TABLES: usize = 5000;
    each("many", |server| {
        let started = Instant::now();
        // Over a few sessions, as creating them is what takes long.
        std::thread::scope(|scope| {
            for part in 0..4 {
                scope.spawn(move || {
                    let connection = server.open(|_| {});
                    let session = connection.open_session().recv_blocking().unwrap().unwrap();
                    let tables: Vec<_> = (0..TABLES)
                        .filter(|table| table % 4 == part)
                        .map(|table| {
                            format!(
                                "create table t{table} (id int primary key, a varchar(20), \
                                 b datetime, c decimal(10, 2), d text, e bigint, f json, g date, \
                                 h int, i int, key a (a), unique key b (b, c))"
                            )
                        })
                        .collect();
                    events(&session.execute(&tables.join(";"), 1));
                });
            }
        });
        println!("created {TABLES} tables within {:?}", started.elapsed());
        for name in ["first", "second"] {
            let started = Instant::now();
            let catalog = read(server, Introspect::schema("otter_many"));
            let elapsed = started.elapsed();
            let schema = catalog.schema("otter_many").unwrap();
            assert_eq!(schema.relations.len(), TABLES);
            assert!(
                schema
                    .relations
                    .iter()
                    .all(|table| table.columns.len() == 10
                        && table.indexes.len() == 3
                        && table.primary_key().is_some())
            );
            println!("read {TABLES} tables within {elapsed:?} ({name} time)");
            assert!(elapsed.as_secs() < 30);
            let table = ObjectName::new("otter_many", "t4999");
            let table = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), table);
            let started = Instant::now();
            let catalog_of_one = read(server, Introspect::object(&table));
            println!("read one of them within {:?}", started.elapsed());
            let alone = &catalog_of_one.schema("otter_many").unwrap().relations;
            assert_eq!(alone[..], [schema.relation("t4999").unwrap().clone()]);
            for sql in ["select * from T", "select A from T4999 where "] {
                let started = Instant::now();
                let found = complete(&Request {
                    sql,
                    offset: sql.len(),
                    dialect: server.session.driver().dialect(),
                    catalog: &catalog,
                    search_path: &["otter_many".into()],
                    keywords: KeywordCase::Keep,
                    aliases: true,
                });
                assert!(!found.items.is_empty());
                println!("completed {sql:?} within {:?}", started.elapsed());
            }
        }
    });
}
