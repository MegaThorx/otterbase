//! Changes tables the way the designer does, and runs plans.

mod common;

use common::{
    block_on,
    catalogs::read,
    run,
    shop::{SHOP, Shop, on_each},
};
use otterbase_core::{
    catalog::*,
    ddl::{ApplyError, ChangeOptions, Plan, PlanStep, Problem, TableDesign, Warning, apply},
};

fn place(design: &TableDesign, name: &str) -> usize {
    design.names.iter().position(|other| other == name).unwrap()
}

#[test]
fn an_existing_table_is_changed() {
    on_each("design_change", |server| {
        let shop = Shop::new(server, SHOP);
        let mut design = shop.open("orders");
        assert!(!design.is_changed());
        assert!(shop.plan(&design).is_empty());

        // Names go round, and what somebody writes goes by the new ones.
        design.name.name = "Purchases".into();
        let (total, note) = (place(&design, "total"), place(&design, "note"));
        design.names[total] = "note".into();
        design.names[note] = "total".into();
        design.table.columns[total].type_name = "numeric(12, 2)".into();
        let paid = design.add_column(9);
        let ix = design.table.columns.len() - 1;
        design.names[ix] = "paid \"in\" full".into();
        design.table.columns[ix].type_name = "bool".into();
        design.table.columns[ix].default = Some("false".into());
        design.table.columns[ix].nullable = false;
        assert_eq!(design.column(ix).unwrap().name, "paid \"in\" full");
        let condition = "CHECK (note > 1 or not \"paid \"\"in\"\" full\")";
        let keyed = design.keyed(shop.ddl, condition);
        assert!(
            keyed.contains("total > 1") && keyed.contains(&paid),
            "{keyed}"
        );
        assert_eq!(design.shown(shop.ddl, &keyed), condition);
        design.table.constraints.push(Constraint {
            name: "settled".into(),
            definition: keyed,
            validated: true,
            ..Constraint::default()
        });
        design.table.indexes.push(Index {
            name: "by_paid".into(),
            keys: vec![IndexKey {
                expression: format!("\"{paid}\""),
                descending: true,
                ..IndexKey::default()
            }],
            valid: true,
            ..Index::default()
        });
        let last = design.table.indexes.len() - 1;
        design.define_index(shop.ddl, last);
        assert!(design.is_changed());

        // It survives being written and read.
        let json = serde_json::to_string(&design).unwrap();
        assert_eq!(serde_json::from_str::<TableDesign>(&json).unwrap(), design);

        let plan = shop.plan(&design);
        let script = plan.to_string();
        assert!(
            !script.contains("DROP TABLE") && !script.contains("DROP COLUMN"),
            "{script}"
        );
        shop.apply(&design, plan)
            .unwrap_or_else(|e| panic!("{e}\n{script}"));
        assert_eq!(
            shop.value("select id, note, total, \"paid \"\"in\"\" full\" from shop.\"Purchases\""),
            "1,500.00,first,f;2,3.00,null,f"
        );
        assert_eq!(shop.value("select * from reports.big"), "1,500.00");
        assert_eq!(
            shop.value("select has_table_privilege('pg_monitor', 'reports.totals', 'select')"),
            "t"
        );
        assert_eq!(
            shop.value(
                "select count(*) from shop.lines l join shop.\"Purchases\" o on o.id = l.order_id"
            ),
            "1"
        );
        let again = shop.open("Purchases");
        assert_eq!(again.table.columns.len(), 6);
        assert!(shop.plan(&again).is_empty());
    });
}

#[test]
fn a_new_table_is_made() {
    on_each("design_new", |server| {
        let shop = Shop::new(server, SHOP);
        let mut design = TableDesign::create("shop");
        assert!(!design.is_changed());
        assert_eq!(
            design.problems(shop.ddl),
            [
                Problem::NoName,
                Problem::ColumnWithoutName(0),
                Problem::ColumnWithoutType(0)
            ]
        );
        design.name.name = "parts".into();
        design.names[0] = "id".into();
        design.table.columns[0].type_name = "bigint".into();
        design.table.columns[0].generated = Generated::IdentityAlways;
        let order = design.add_column(1);
        design.names[1] = "Order".into();
        design.table.columns[1].type_name = "int".into();
        let label = design.add_column(2);
        design.names[2] = "label".into();
        design.table.columns[2].type_name = "text".into();
        assert!(design.move_column(shop.ddl, 2, 1));
        let id = design.table.columns[0].name.clone();
        design.table.constraints.push(Constraint {
            kind: ConstraintKind::PrimaryKey,
            columns: vec![id],
            validated: true,
            ..Constraint::default()
        });
        design.define_constraint(shop.ddl, 0);
        design.table.foreign_keys.push(ForeignKey {
            columns: vec![order],
            references: ObjectName::new("shop", "orders"),
            on_delete: ForeignKeyAction::Cascade,
            validated: true,
            ..ForeignKey::default()
        });
        design.define_foreign_key(shop.ddl, 0);
        design.table.indexes.push(Index {
            unique: true,
            keys: vec![IndexKey {
                expression: format!("lower(\"{label}\")"),
                ..IndexKey::default()
            }],
            ..Index::default()
        });
        design.define_index(shop.ddl, 0);
        // Its name is up to the server.
        let key = design.table.columns[0].name.clone();
        design.sequences.push((
            key,
            Sequence {
                type_name: "bigint".into(),
                start: 100,
                increment: 5,
                min: 1,
                max: i64::MAX,
                cache: 1,
                ..Sequence::default()
            },
        ));
        design.table.comment = Some("What's in it".into());
        let plan = shop.plan(&design);
        let script = plan.to_string();
        assert!(
            plan.steps
                .iter()
                .all(|step| step.warnings.iter().all(|w| !w.is_serious())),
            "{script}"
        );
        assert!(script.starts_with("CREATE TABLE shop.parts (\n    id bigint GENERATED ALWAYS AS IDENTITY (INCREMENT BY 5 START WITH 100),\n    label text,\n    \"Order\" int,\n    PRIMARY KEY (id)"), "{script}");
        shop.apply(&design, plan)
            .unwrap_or_else(|e| panic!("{e}\n{script}"));
        run(
            shop.session(),
            "insert into shop.parts (label, \"Order\") values ('x', 1), ('y', 1)",
        );
        assert_eq!(shop.value("select max(id) from shop.parts"), "105");
        assert!(shop.plan(&shop.open("parts")).is_empty());
    });
}

#[test]
fn a_change_reaches_partitions_and_children() {
    on_each("design_children", |server| {
        let shop = Shop::new(
            server,
            "create schema shop;
             create table shop.e (id int not null, at date not null, n int default 1) partition by range (at);
             create table shop.e1 partition of shop.e for values from ('2024-01-01') to ('2025-01-01');
             create view shop.v as select id, n from shop.e1;
             create table shop.p (id int, note text);
             create table shop.c (extra int) inherits (shop.p);
             insert into shop.e values (1, '2024-02-02', 5);
             insert into shop.c values (1, 'x', 2);",
        );
        for table in ["e", "p"] {
            let mut design = shop.open(table);
            design.table.columns[0].type_name = "bigint".into();
            design.names[0] = "Key".into();
            let last = design.table.columns.len();
            design.add_column(last);
            design.names[last] = "more".into();
            design.table.columns[last].type_name = "text".into();
            let plan = shop.plan(&design);
            let script = plan.to_string();
            shop.apply(&design, plan)
                .unwrap_or_else(|e| panic!("{e}\n{script}"));
            assert!(shop.plan(&shop.open(table)).is_empty());
        }
        assert_eq!(shop.value("select * from shop.v"), "1,5");
        assert_eq!(shop.value("select \"Key\", more from shop.c"), "1,null");
    });
}

#[test]
fn a_column_in_use_is_named() {
    on_each("design_use", |server| {
        let shop = Shop::new(server, SHOP);
        let mut design = shop.open("orders");
        design.remove_column(place(&design, "total"));
        assert!(
            design
                .table
                .constraints
                .iter()
                .all(|c| c.name != "positive")
        );
        let problems = design.problems(shop.ddl);
        assert_eq!(
            problems.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["reports.totals still uses the column total."]
        );
    });
}

#[test]
fn others_are_not_overwritten() {
    on_each("design_conflict", |server| {
        let shop = Shop::new(server, SHOP);
        let mut design = shop.open("orders");
        let note = place(&design, "note");
        design.names[note] = "remark".into();
        design.table.comment = Some("Mine".into());
        // Counting rows and using them is no change.
        run(
            shop.session(),
            "insert into shop.orders (customer) values (1); analyze shop.orders",
        );
        run(
            shop.session(),
            "alter table shop.orders add column theirs int; comment on column shop.orders.id is 'Theirs'",
        );
        let plan = shop.plan(&design);
        let now = match shop.apply(&design, plan) {
            Err(ApplyError::Changed(now)) => now,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            shop.value("select obj_description('shop.orders'::regclass)"),
            "null"
        );
        assert!(design.rebase(now));
        let plan = shop.plan(&design);
        let script = plan.to_string();
        assert!(
            !script.contains("theirs") && !script.contains("Theirs"),
            "{script}"
        );
        shop.apply(&design, plan).unwrap();
        assert_eq!(
            shop.value("select remark, theirs from shop.orders where id = 1"),
            "first,null"
        );

        // Gone altogether.
        let design = shop.open("lines");
        let mut other = design.clone();
        other.table.comment = Some("x".into());
        run(shop.session(), "drop table shop.lines");
        let plan = shop.plan(&other);
        assert!(matches!(
            shop.apply(&other, plan),
            Err(ApplyError::Changed(_))
        ));
    });
}

/// Reading lets go of locks after a moment, see `introspect::prepare`. Saving
/// has to try again, and to wait for its own statements.
#[test]
fn others_may_be_busy_for_a_moment() {
    on_each("design_busy", |server| {
        let shop = Shop::new(server, SHOP);
        let session = server.databases[0].0.open_session();
        let session = session.recv_blocking().unwrap().unwrap();
        run(
            shop.session(),
            "create view shop.seen as select l.* from shop.lines l join shop.orders o on true",
        );
        for (sql, comment) in [
            // Reading the view has to wait for this one,
            ("lock table shop.lines in access exclusive mode", "one"),
            // and changing the table for this one.
            ("insert into shop.orders (customer) values (1)", "two"),
        ] {
            let mut design = shop.open("orders");
            design.table.comment = Some(comment.into());
            design.add_column(design.table.columns.len());
            let ix = design.table.columns.len() - 1;
            design.names[ix] = comment.into();
            design.table.columns[ix].type_name = "integer".into();
            let plan = shop.plan(&design);
            run(&session, "begin");
            run(&session, sql);
            let result = std::thread::scope(|scope| {
                let other = scope.spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    run(&session, "commit");
                });
                let result = shop.apply(&design, plan);
                other.join().unwrap();
                result
            });
            result.unwrap_or_else(|error| panic!("{sql}: {error:?}"));
        }
    });
}

#[test]
fn a_failure_says_how_far_it_got() {
    on_each("design_fail", |server| {
        let shop = Shop::new(server, SHOP);
        let step = |sql: &str| PlanStep::new(ObjectRef::schema("shop"), sql);
        let plan = Plan {
            steps: vec![
                step("create table shop.one ()"),
                step("create index concurrently on shop.orders (note)").alone(),
                step("create table shop.two ()"),
                step("create table shop.orders ()"),
                step("create table shop.three ()"),
            ],
            delimiter: None,
        };
        let Err(ApplyError::Failed {
            applied,
            step: at,
            error,
            uncertain,
            ..
        }) = shop.run(plan, None)
        else {
            panic!()
        };
        assert_eq!((applied, at, uncertain), (2, Some(3), false));
        assert_eq!(error.code.as_deref(), Some("42P07"));
        let there = "select string_agg(relname, ',' order by relname) from pg_class \
                     where relname in ('one', 'two', 'three')";
        assert_eq!(shop.value(there), "one");

        // Nothing to blame but the end of the transaction.
        run(
            shop.session(),
            "create table shop.late (id int primary key, other int references shop.late deferrable initially deferred)",
        );
        let plan = Plan {
            steps: vec![step("insert into shop.late values (1, 7)")],
            delimiter: None,
        };
        let failed = shop.run(plan, None);
        assert!(
            matches!(
                failed,
                Err(ApplyError::Failed {
                    applied: 0,
                    step: None,
                    uncertain: false,
                    ..
                })
            ),
            "{failed:?}"
        );

        // Someone who stops it gets everything back.
        let plan = Plan {
            steps: vec![
                step("create table shop.four ()"),
                step("select pg_sleep(30)"),
            ],
            delimiter: None,
        };
        let work = apply(&server.databases[0].0, plan, None);
        std::thread::sleep(std::time::Duration::from_millis(400));
        work.cancel();
        let failed = block_on(work.finish());
        assert!(
            matches!(
                failed,
                Err(ApplyError::Failed {
                    applied: 0,
                    step: Some(1),
                    ..
                })
            ),
            "{failed:?}"
        );
        assert_eq!(shop.value("select to_regclass('shop.four')"), "null");
    });
}

/// What the designer reads is enough: it leads to the same script as
/// comparing the whole database.
#[test]
fn dependents_come_along() {
    on_each("design_dependents", |server| {
        let sql = format!(
            "{SHOP}
             create type shop.mood as enum ('a', 'b');
             create domain shop.price as int check (value > 0);
             create table shop.moods (m shop.mood default 'a', l shop.mood[], p shop.price);
             create view reports.moods as select m from shop.moods;
             create function shop.twice(n int) returns int language sql immutable as 'select n * 2';
             create table shop.uses (n int default shop.twice(1), check (shop.twice(n) > 0));
             create index on shop.uses (shop.twice(n));
             create policy p on shop.uses using (shop.twice(n) > 1);
             create function shop.touch() returns trigger language plpgsql as 'begin return new; end';
             create trigger t before insert on shop.uses for each row execute function shop.touch();
             create rule r as on delete to shop.lines do also delete from shop.uses;"
        );
        let shop = Shop::new(server, &sql);
        let whole = server.read(0);
        let options = ChangeOptions {
            major: server.major,
            ..ChangeOptions::default()
        };
        let mut objects = Vec::new();
        for schema in whole
            .schemas
            .iter()
            .filter(|s| ["shop", "reports"].contains(&s.name.as_str()))
        {
            let name = |name: &str| ObjectName::new(schema.name.clone(), name);
            objects.extend(
                schema
                    .relations
                    .iter()
                    .map(|r| ObjectRef::new(ObjectKind::Relation(r.kind), name(&r.name))),
            );
            objects.extend(
                schema
                    .types
                    .iter()
                    .map(|t| ObjectRef::new(ObjectKind::Type(t.kind), name(&t.name))),
            );
            objects.extend(schema.routines.iter().map(|r| {
                ObjectRef::new(ObjectKind::Routine(r.kind), name(&r.name))
                    .with_detail(r.signature.clone())
            }));
        }
        assert!(objects.len() >= 12);
        for object in objects {
            let part = read(&server.databases[0].0, Introspect::with_dependents(&object));
            let options = ChangeOptions {
                recreate: vec![object.clone()],
                ..options.clone()
            };
            let steps = |catalog: &Catalog| {
                let plan = server.plan_with(catalog, catalog, &Default::default(), &options);
                let mut steps: Vec<_> = plan.steps.into_iter().map(|s| s.step.sql).collect();
                steps.sort();
                steps
            };
            assert_eq!(steps(&part), steps(&whole), "{object:?}");
            // And it works, if there is nothing to lose.
            let plan = server.plan_with(&part, &part, &Default::default(), &options);
            let loses = plan.steps.iter().any(|s| {
                s.warnings
                    .iter()
                    .any(|w| matches!(w, Warning::LosesData(_)))
            });
            if !loses {
                server
                    .play(0, &plan)
                    .unwrap_or_else(|e| panic!("{object:?}\n{e}\n{plan}"));
            }
        }
        assert!(shop.plan(&shop.open("orders")).is_empty());
    });
}
