//! Models next to a real database, in both directions.

mod common;

use std::collections::BTreeSet;

use common::{
    catalogs::{everything, writer},
    server::Server,
    shop::{SHOP, on_each},
};
use otterbase_core::{
    Session,
    catalog::*,
    ddl::{self, ApplyError},
    model::{Comparison, Model, State},
};

const MORE: &str = "
create type shop.mood as enum ('sad', 'ok');
create domain shop.label as text check (value <> '');
create sequence shop.numbers;
create table shop.notes (
  id serial primary key, number bigint default nextval('shop.numbers'),
  mood shop.mood default 'ok', label shop.label, \"Order\" int references shop.orders,
  size int, double int generated always as (size * 2) stored,
  unique (number, \"Order\"), check (size between 1 and 9),
  exclude using gist (int4range(size, size + 1) with &&)
);
comment on column shop.notes.size is 'In ''cm''';
create unique index on shop.notes (label desc nulls last) include (size);
create table shop.log (at date not null, text varchar(9)) partition by range (at);
create table shop.log_1 partition of shop.log for values from ('2020-01-01') to ('2021-01-01');
";

fn name(table: &str) -> ObjectName {
    ObjectName::new("shop", table)
}

fn tables(catalog: &Catalog) -> BTreeSet<ObjectName> {
    let schema = catalog.schema("shop").unwrap();
    let all = schema.relations.iter();
    all.map(|table| name(&table.name)).collect()
}

fn compare(server: &Server, which: usize, model: &Model) -> Comparison {
    let now = everything(&server.databases[which].0);
    Comparison::new(writer(&server.admin), server.major, model, &now, None).unwrap()
}

fn all(comparison: &Comparison) -> BTreeSet<ObjectName> {
    let all = comparison.differences.iter();
    all.map(|one| one.object.name.clone()).collect()
}

#[test]
fn a_model_of_a_database_is_the_same() {
    on_each("model_same", |server| {
        server.fill(0, &format!("{SHOP}{MORE}")).unwrap();
        let now = server.read(0);
        let model = Model::of("postgres", &now, &tables(&now));
        assert_eq!(compare(server, 0, &model).differences, []);

        let text = model.to_text();
        let back = Model::from_text(&text).unwrap();
        assert_eq!(back, model, "{text}");
        assert_eq!(compare(server, 0, &back).differences, []);

        // An empty database gets everything, by script or by plan.
        server.fill(1, &back.script().unwrap().to_string()).unwrap();
        assert_eq!(compare(server, 1, &back).differences, [], "{text}");
        server.fill(1, "").unwrap();
        let comparison = compare(server, 1, &back);
        let missing = |one: &otterbase_core::model::Difference| one.state == State::Missing;
        assert!(comparison.differences.iter().all(missing));
        let plan = comparison.plan(&all(&comparison));
        server.play(1, &plan).unwrap();
        assert_eq!(compare(server, 1, &back).differences, []);
    });
}

#[test]
fn only_changes_that_matter_stop_a_plan() {
    on_each("model_others", |server| {
        server.fill(0, SHOP).unwrap();
        let now = server.read(0);
        let mut model = Model::of("postgres", &now, &tables(&now));
        let mut design = model.design(&name("customers")).unwrap();
        design.table.comment = Some("People".into());
        model = model.changed(Some(&name("customers")), &design).unwrap();
        let (connection, session) = &server.databases[0];
        let apply = |sql: &str| {
            let comparison = compare(server, 0, &model);
            let plan = comparison.plan(&all(&comparison));
            assert!(!plan.steps.is_empty());
            let baseline = comparison.baseline(&plan);
            common::run(session, sql);
            common::block_on(ddl::apply(connection, plan, Some(baseline)).finish())
        };
        let stopped = apply("alter table shop.customers add something int");
        assert!(
            matches!(stopped, Err(ApplyError::Changed(_))),
            "{stopped:?}"
        );
        let done = apply("create schema other; create table other.t (id int)");
        assert!(done.is_ok(), "{done:?}");
    });
}

#[test]
fn both_sides_can_follow() {
    on_each("model_both", |server| {
        server.fill(0, SHOP).unwrap();
        let now = server.read(0);
        let mut model = Model::of("postgres", &now, &tables(&now));

        let mut design = model.design(&name("customers")).unwrap();
        design.name.name = "people".into();
        design.names[1] = "full name".into();
        design.table.columns[1].type_name = "varchar(80)".into();
        model = model.changed(Some(&name("customers")), &design).unwrap();
        let mut design = model.draft("shop");
        design.name.name = "parts".into();
        model = model.changed(None, &design).unwrap();
        model
            .relate((&name("lines"), None), (&name("parts"), None))
            .unwrap();

        let comparison = compare(server, 0, &model);
        let found: Vec<_> = (comparison.differences.iter())
            .map(|one| (one.object.name.name.as_str(), one.state))
            .collect();
        assert_eq!(
            found,
            [
                ("lines", State::Different),
                ("parts", State::Missing),
                ("people", State::Different)
            ]
        );
        assert_eq!(comparison.differences[2].was, Some(name("customers")));

        // One at a time, with what it can't be without.
        let plan = comparison.plan(&[name("lines")].into()).to_string();
        assert!(plan.contains("parts") && !plan.contains("people"), "{plan}");

        // The database follows and keeps its data, its views, and its rights.
        let plan = comparison.plan(&all(&comparison));
        let script = plan.to_string();
        assert!(!script.contains("DROP TABLE"), "{script}");
        server.play(0, &plan).unwrap();
        assert_eq!(compare(server, 0, &model).differences, []);
        let (_, session) = &server.databases[0];
        let rows = common::fetch(session, "select \"full name\" from shop.people").unwrap();
        assert_eq!(rows.len(), 2);
        common::run(session, "select * from reports.big");

        // The other way round.
        common::run(
            session,
            "alter table shop.orders add paid bool not null default false;
             create type shop.kind as enum ('a');
             create table shop.new (id int primary key, kind shop.kind);
             drop table shop.lines",
        );
        let comparison = compare(server, 0, &model);
        let found: Vec<_> = (comparison.differences.iter())
            .map(|one| (one.object.name.name.as_str(), one.state))
            .collect();
        assert_eq!(
            found,
            [
                ("lines", State::Missing),
                ("new", State::Extra),
                ("orders", State::Different)
            ]
        );
        let taken = comparison.take(&model, &all(&comparison));
        assert_eq!(compare(server, 0, &taken).differences, []);
        assert!(taken.catalog.relation(&name("lines")).is_none());
        let schema = taken.catalog.schema("shop").unwrap();
        assert!(schema.data_type("kind").is_some());
        // What isn't in the model goes only if that is chosen.
        let comparison = compare(server, 0, &model);
        let plan = comparison.plan(&[name("orders")].into()).to_string();
        assert!(!plan.contains("DROP TABLE"), "{plan}");
        let plan = comparison.plan(&[name("new")].into()).to_string();
        assert!(plan.contains("DROP TABLE"), "{plan}");
    });
}

#[test]
fn a_rename_can_be_taken_back_from_the_database() {
    on_each("model_rename", |server| {
        server.fill(0, SHOP).unwrap();
        let now = server.read(0);
        let model = Model::of("postgres", &now, &tables(&now));
        let mut design = model.design(&name("customers")).unwrap();
        design.name.name = "people".into();
        design.names[1] = "title".into();
        let mut changed = model.changed(Some(&name("customers")), &design).unwrap();
        changed.look.colors.insert(name("people"), 3);
        let comparison = compare(server, 0, &changed);
        let back = comparison.take(&changed, &all(&comparison));
        assert_eq!(back.catalog, model.catalog);
        assert!(back.renames.is_empty(), "{:?}", back.renames);
        assert_eq!(back.look.colors[&name("customers")], 3);
    });
}

#[test]
fn a_schema_can_have_another_name_there() {
    on_each("model_schema", |server| {
        server.fill(0, &format!("{SHOP}{MORE}")).unwrap();
        let now = server.read(0);
        let model = Model::of("postgres", &now, &tables(&now));
        server.fill(1, "create schema \"The shop\"").unwrap();
        let compare = || {
            let now = everything(&server.databases[1].0);
            let schema = Some(("shop", "The shop"));
            Comparison::new(writer(&server.admin), server.major, &model, &now, schema).unwrap()
        };
        let comparison = compare();
        let plan = comparison.plan(&all(&comparison));
        server.play(1, &plan).unwrap();
        assert_eq!(compare().differences, []);
        let (_, session) = &server.databases[1];
        common::run(session, "alter table \"The shop\".orders add extra int");
        let comparison = compare();
        let taken = comparison.take(&model, &all(&comparison));
        let orders = taken.catalog.relation(&name("orders")).unwrap();
        assert!(orders.column("extra").is_some());
        assert_eq!(orders.foreign_keys[0].references, name("customers"));
        assert!(taken.catalog.schema("The shop").is_none());
    });
}

#[test]
fn what_somebody_types_is_known_again() {
    on_each("model_typed", |server| {
        let mut model = Model::new("postgres", "shop");
        let mut design = model.draft("shop");
        design.name.name = "things".into();
        let ddl = writer(&server.admin);
        for (ix, (column, type_name, default)) in [
            ("label", "varchar(20)", Some("'none'")),
            ("price", "numeric(10, 2)", Some("0")),
            ("made", "timestamptz", Some("NOW()")),
            ("tags", "text[]", Some("array['a']")),
        ]
        .into_iter()
        .enumerate()
        {
            design.add_column(usize::MAX);
            design.names[ix + 1] = column.into();
            design.table.columns[ix + 1].type_name = type_name.into();
            design.table.columns[ix + 1].default = default.map(str::to_owned);
        }
        let check = "check (price>=0 and label <> 'x')";
        design.table.constraints.push(Constraint {
            definition: design.keyed(ddl, check),
            validated: true,
            ..Constraint::default()
        });
        let label = design.table.columns[1].name.clone();
        design.table.indexes.push(Index {
            name: "by_label".into(),
            keys: vec![IndexKey {
                expression: format!("lower(\"{label}\")"),
                ..IndexKey::default()
            }],
            valid: true,
            ..Index::default()
        });
        design.define_index(ddl, 0);
        model = model.changed(None, &design).unwrap();
        server.fill(0, "").unwrap();
        let comparison = compare(server, 0, &model);
        let chosen = all(&comparison);
        server.play(0, &comparison.plan(&chosen)).unwrap();
        // It has its own words for it, which the model takes over.
        model.settle(&server.read(0), &chosen);
        assert_eq!(compare(server, 0, &model).differences, []);
        let table = model.catalog.relation(&name("things")).unwrap();
        assert!(table.constraints.iter().all(|one| !one.name.is_empty()));
        assert_eq!(table.columns.len(), 5);
    });
}

/// On servers where a schema is a database, next to others.
fn a_model_moves_to_another_schema(variable: &str) {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("SKIPPED: {variable} is not set");
        return;
    };
    let (_core, connection) = common::open_url(&url, |_| {});
    let ddl = writer(&connection);
    if !ddl.can_alter() {
        return;
    }
    let session = connection.open_session().recv_blocking();
    let session = session.unwrap().unwrap();
    let run_id = std::process::id();
    let (a, b) = (format!("model_{run_id}_a"), format!("model_{run_id}_b"));
    let _dropped = Dropped(&session, [a.clone(), b.clone()]);
    for sql in [
        format!("create database {a}"),
        format!("create database {b}"),
        format!(
            "create table {a}.customers (
                id int unsigned not null auto_increment primary key,
                email varchar(80) character set ascii not null default 'none',
                mood enum('sad', 'it''s ok') default 'sad' comment 'How ''they'' are',
                made timestamp not null default current_timestamp on update current_timestamp,
                size int generated always as (length(email) * 2) virtual,
                unique by_email (email), key by_mood (mood, made desc),
                constraint has_at check (email like '%@%')
            ) comment = 'People'"
        ),
        format!(
            "create table {a}.orders (
                id int unsigned not null, line int not null, customer int unsigned,
                primary key (id, line),
                constraint of_customer foreign key (customer) references {a}.customers (id)
                    on delete set null
            )"
        ),
        format!(
            "create view {a}.moods as select mood, count(*) as n from {a}.customers group by 1"
        ),
    ] {
        common::run(&session, &sql);
    }
    let read = || {
        let what = Introspect {
            schemas: Schemas::Named(vec![a.clone(), b.clone()]),
            definitions: true,
            ..Introspect::default()
        };
        common::catalogs::read(&connection, what)
    };
    let of = |table: &str| ObjectName::new(a.clone(), table);
    let tables = [of("customers"), of("orders")].into();
    let id = &connection.profile().params.driver;
    let model = Model::of(id, &read(), &tables);
    let text = model.to_text();
    let model = Model::from_text(&text).unwrap();
    let major = connection.server().major;
    let compare =
        |schema: &str| Comparison::new(ddl, major, &model, &read(), Some((&a, schema))).unwrap();
    assert_eq!(model.tables().count(), 2, "{text}");
    assert_eq!(compare(&a).differences, [], "{text}");

    let comparison = compare(&b);
    assert_eq!(comparison.differences.len(), 2);
    let plan = comparison.plan(&all(&comparison));
    for step in &plan.steps {
        common::run(&session, &step.step.sql);
    }
    assert_eq!(compare(&b).differences, [], "{plan}");

    // Changes find their way, too.
    let mut design = model.design(&of("customers")).unwrap();
    design.names[1] = "mail".into();
    let changed = model.changed(Some(&of("customers")), &design).unwrap();
    let comparison = Comparison::new(ddl, major, &changed, &read(), Some((&a, &b))).unwrap();
    let plan = comparison.plan(&all(&comparison));
    assert!(!plan.to_string().contains("DROP COLUMN"), "{plan}");
    for step in &plan.steps {
        common::run(&session, &step.step.sql);
    }
    let comparison = Comparison::new(ddl, major, &changed, &read(), Some((&a, &b))).unwrap();
    let settled = comparison.settle(&changed, &[ObjectName::new(b.clone(), "customers")].into());
    let comparison = Comparison::new(ddl, major, &settled, &read(), Some((&a, &b))).unwrap();
    assert_eq!(comparison.differences, []);
}

/// Databases that go even if a check fails.
struct Dropped<'a>(&'a Session, [String; 2]);

impl Drop for Dropped<'_> {
    fn drop(&mut self) {
        for name in &self.1 {
            let _ = common::fetch(self.0, &format!("drop database if exists {name}"));
        }
    }
}

#[test]
fn moves_on_mysql() {
    a_model_moves_to_another_schema("OTTERBASE_TEST_MYSQL_URL");
}

#[test]
fn moves_on_mariadb() {
    a_model_moves_to_another_schema("OTTERBASE_TEST_MARIADB_URL");
}
