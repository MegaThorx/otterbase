//! Runs plans the way the app does. Nothing can be taken back here, so what
//! matters is what is there after a failure, and what is said about it.

use std::sync::Arc;

use otterbase_core::{
    Connection,
    catalog::*,
    ddl::{
        ApplyError, Baseline, ChangeOptions, Plan, PlanStep, Rescue, TableDesign, TextPlan, apply,
        definition, save_text,
    },
};

use crate::{
    Server,
    common::{block_on, fetch, run},
    each, server,
};

struct Bench<'a> {
    server: &'a Server,
    connection: Connection,
    /// The database of this test.
    place: String,
}

struct Opened {
    object: ObjectRef,
    catalog: Arc<Catalog>,
}

impl<'a> Bench<'a> {
    fn new(server: &'a Server, sql: &str) -> Self {
        run(&server.session, sql);
        Self {
            place: server::cell(&server.session, "select database()"),
            // Without a database, as most connections are.
            connection: server.open(|profile| profile.params.database.clear()),
            server,
        }
    }

    fn cell(&self, sql: &str) -> String {
        server::cell(&self.server.session, sql)
    }

    fn name(&self, name: &str) -> ObjectName {
        ObjectName::new(self.place.as_str(), name)
    }

    fn open(&self, object: ObjectRef) -> Opened {
        let what = Introspect::with_dependents(&object);
        let catalog = self.connection.introspect(what).recv_blocking().unwrap();
        Opened {
            object,
            catalog: Arc::new(catalog.unwrap()),
        }
    }

    fn text(&self, opened: &Opened) -> String {
        definition(
            self.connection.ddl().unwrap(),
            &opened.catalog,
            &opened.object,
        )
        .unwrap()
    }

    fn plan(&self, opened: Option<&Opened>, text: &str) -> TextPlan {
        let old = opened.map(|opened| (&*opened.catalog, &opened.object));
        let options = ChangeOptions {
            major: self.connection.server().major,
            ..ChangeOptions::default()
        };
        let ddl = self.connection.ddl().unwrap();
        save_text(self.connection.dialect(), ddl, old, text, &options).unwrap()
    }

    fn run(&self, opened: Option<&Opened>, plan: Plan) -> Result<(), ApplyError> {
        let baseline = opened.map(|opened| Baseline {
            what: Introspect::with_dependents(&opened.object),
            catalog: opened.catalog.clone(),
        });
        block_on(apply(&self.connection, plan, baseline).finish()).map(|_| ())
    }

    /// Opens something, changes its text, and saves it.
    fn save(&self, object: ObjectRef, change: impl FnOnce(String) -> String) -> Plan {
        let opened = self.open(object);
        let plan = self.plan(Some(&opened), &change(self.text(&opened))).plan;
        let result = self.run(Some(&opened), plan.clone());
        result.unwrap_or_else(|error| panic!("{error}\n{plan}"));
        plan
    }
}

fn step(sql: &str) -> PlanStep {
    PlanStep::new(ObjectRef::schema("x"), sql).alone()
}

fn plan(steps: Vec<PlanStep>) -> Plan {
    Plan {
        steps,
        delimiter: None,
    }
}

#[test]
fn a_failure_says_how_far_it_got() {
    each("saving_fail", |server| {
        let bench = Bench::new(server, "create table t (a int)");
        let own = &bench.place;
        let steps = vec![
            step(&format!("create table {own}.one (a int)")),
            step("set @x = 1").session(),
            step(&format!("create table {own}.t (a int)")),
            step(&format!("create table {own}.three (a int)")),
        ];
        let failing = plan(steps);
        let failed = bench.run(None, failing.clone()).unwrap_err();
        let ApplyError::Failed {
            applied,
            step: at,
            error,
            uncertain,
            restored,
        } = failed
        else {
            panic!("{failed}")
        };
        assert_eq!((applied, at, uncertain), (2, Some(2), false));
        assert_eq!(failing.count(applied), 1);
        assert_eq!(error.code.as_deref(), Some("1050"));
        assert!(restored.is_none());
        let tables = format!(
            "select group_concat(table_name order by 1) from information_schema.tables \
             where table_schema = '{own}'"
        );
        assert_eq!(bench.cell(&tables), "one,t");

        // What a step has taken away comes back.
        let mut last = step(&format!("create table {own}.t (a nonsense)"));
        last.rescue = Some(Rescue {
            steps: 1,
            sql: vec![format!("create table {own}.t (a int, back int)")],
        });
        let steps = vec![step(&format!("drop table {own}.t")), last];
        let failed = bench.run(None, plan(steps.clone())).unwrap_err();
        assert!(
            matches!(
                failed,
                ApplyError::Failed {
                    applied: 0,
                    step: Some(1),
                    uncertain: false,
                    restored: Some(Ok(())),
                    ..
                }
            ),
            "{failed:?}"
        );
        assert_eq!(bench.cell(&tables), "one,t");

        // And if not, it says so.
        let mut steps = steps;
        steps[1].rescue.as_mut().unwrap().sql = vec!["create nothing".into()];
        let failed = bench.run(None, plan(steps)).unwrap_err();
        assert!(
            matches!(
                failed,
                ApplyError::Failed {
                    applied: 1,
                    restored: Some(Err(_)),
                    ..
                }
            ),
            "{failed:?}"
        );
    });
}

#[test]
fn a_replaced_routine_keeps_what_it_had() {
    each("saving_routine", |server| {
        let bench = Bench::new(
            server,
            "drop user if exists otter_runner; create user otter_runner; \
             drop user if exists otter_owner; create user otter_owner; \
             set sql_mode = 'ANSI_QUOTES'",
        );
        run(
            &server.session,
            "create definer = otter_owner procedure p() sql security invoker \
             comment 'Old' select 'one' as \"a b\"",
        );
        run(&server.session, "set sql_mode = default");
        let own = bench.place.clone();
        let grant = format!("grant execute on procedure {own}.p to otter_runner");
        run(&server.session, &grant);
        let object = ObjectRef::new(ObjectKind::Routine(RoutineKind::Procedure), bench.name("p"));
        let object = object.with_detail("");
        let state = || {
            let routine = format!(
                "select concat_ws('|', definer, sql_mode, routine_comment) \
                 from information_schema.routines where routine_schema = '{own}'"
            );
            let grants = format!(
                "select group_concat(user, proc_priv) from mysql.procs_priv where db = '{own}'"
            );
            (bench.cell(&routine), bench.cell(&grants))
        };
        let before = state();
        assert_eq!(before.0, "otter_owner@%|ANSI_QUOTES|Old");
        assert_eq!(before.1, "otter_runnerExecute");

        bench.save(object.clone(), |text| {
            // Whoever leaves the definer out doesn't mean to become it.
            let text = text.replace("'one'", "'two'");
            text.replace("DEFINER=`otter_owner`@`%` ", "")
        });
        assert_eq!(state(), before);
        assert_eq!(bench.cell(&format!("call {own}.p()")), "two");

        // A mistake leaves the old one alone.
        let opened = bench.open(object.clone());
        let text = bench.text(&opened);
        let wrong = bench.plan(Some(&opened), &text.replace("'two'", "from from"));
        let failed = bench.run(Some(&opened), wrong.plan.clone()).unwrap_err();
        let ApplyError::Failed { applied, .. } = failed else {
            panic!("{failed:?}")
        };
        assert_eq!(wrong.plan.count(applied), 0);
        assert_eq!(state(), before);

        // Even if it only turns out at the last moment.
        if !server.is_maria {
            let mut late = bench.plan(Some(&opened), &text.replace("'two'", "'three'"));
            let create = late
                .plan
                .steps
                .iter_mut()
                .find(|step| step.rescue.is_some());
            create.unwrap().step.sql = "create nonsense".into();
            let failed = bench.run(Some(&opened), late.plan).unwrap_err();
            assert!(
                matches!(
                    failed,
                    ApplyError::Failed {
                        restored: Some(Ok(())),
                        ..
                    }
                ),
                "{failed:?}"
            );
            assert_eq!(state(), before);
            assert_eq!(bench.cell(&format!("call {own}.p()")), "two");
        }

        // Another name takes the rights along.
        bench.save(object, |text| text.replace("`p`", "`p 2`"));
        assert_eq!(state(), before);
        run(&server.session, "drop user otter_runner, otter_owner");
    });
}

#[test]
fn definitions_are_saved() {
    each("saving_texts", |server| {
        let bench = Bench::new(
            server,
            "create table t (a int, b varchar(50) default ''); insert into t values (1, 'x'); \
             create view v as select a from t; \
             create view w as select a from v; \
             create trigger one before insert on t for each row set new.b = concat(new.b, '1'); \
             create trigger two before insert on t for each row set new.b = concat(new.b, '2'); \
             create event e on schedule every 1 day comment 'Daily' do set @a = 1",
        );
        let own = bench.place.clone();
        let view = ObjectRef::new(ObjectKind::Relation(RelationKind::View), bench.name("v"));
        // Without a schema, it means the one of the view.
        bench.save(view.clone(), |_| {
            "create view v as select a, b from t".into()
        });
        assert_eq!(bench.cell(&format!("select b from {own}.v")), "x");
        let trigger =
            |name: &str| ObjectRef::new(ObjectKind::Trigger, bench.name("t")).with_detail(name);
        // It keeps its place.
        bench.save(trigger("one"), |text| text.replace("'1'", "'one'"));
        run(
            &server.session,
            "delete from t; insert into t (a) values (1)",
        );
        assert_eq!(bench.cell("select b from t"), "one2");

        // One that can't work leaves the old one, and no locks.
        let opened = bench.open(trigger("one"));
        let text = bench.text(&opened).replace("new.b = ", "new.nothing = ");
        let wrong = bench.plan(Some(&opened), &text);
        let failed = bench.run(Some(&opened), wrong.plan).unwrap_err();
        assert!(matches!(failed, ApplyError::Failed { .. }), "{failed:?}");
        run(
            &server.session,
            "delete from t; insert into t (a) values (1)",
        );
        assert_eq!(bench.cell("select b from t"), "one2");
        let count = "select count(*) from information_schema.triggers \
                     where trigger_schema = database()";
        assert_eq!(bench.cell(count), "2");

        let event = ObjectRef::new(ObjectKind::Event, bench.name("e"));
        bench.save(event, |text| {
            text.replace("1 DAY", "2 DAY").replace("@a = 1", "@a = 2")
        });
        let schedule = "select concat(interval_value, event_definition, event_comment) \
                        from information_schema.events where event_schema = database()";
        assert_eq!(bench.cell(schedule), "2set @a = 2Daily");

        // Something new, with more than one statement in it.
        let text = format!(
            "delimiter //\ncreate procedure {own}.made()\nbegin\n  set @x = 1;\n  \
             select @x + 1;\nend//\ndelimiter ;\n"
        );
        let new = bench.plan(None, &text);
        assert!(new.plan.to_string().to_lowercase().contains("delimiter"));
        bench.run(None, new.plan).unwrap();
        assert_eq!(bench.cell("call made()"), "2");

        // Somebody else was there first.
        let opened = bench.open(view);
        run(&server.session, "create or replace view v as select 5 as a");
        let mine = bench.plan(Some(&opened), "create view v as select 6 as a");
        let changed = bench.run(Some(&opened), mine.plan).unwrap_err();
        assert!(matches!(changed, ApplyError::Changed(_)), "{changed:?}");
        assert_eq!(bench.cell("select a from v"), "5");
    });
}

#[test]
fn a_table_takes_its_views_along() {
    each("saving_table", |server| {
        let bench = Bench::new(
            server,
            "create table t (id int primary key, a int); insert into t values (1, 2); \
             create table c (t int, constraint f foreign key (t) references t (id)); \
             create view v as select id, a from t; \
             create view w as select a from v; \
             create trigger tr before insert on t for each row set new.a = 1",
        );
        let table = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), bench.name("t"));
        let opened = bench.open(table);
        let names = |catalog: &Catalog| -> Vec<String> {
            let relations = catalog.schema(&bench.place).unwrap().relations.iter();
            relations.map(|relation| relation.name.clone()).collect()
        };
        assert_eq!(names(&opened.catalog), ["c", "t", "v", "w"]);
        let mut design = TableDesign::open(opened.catalog.clone(), &bench.name("t")).unwrap();
        design.names[1] = "x".into();
        let options = ChangeOptions {
            major: bench.connection.server().major,
            ..ChangeOptions::default()
        };
        let plan = design.plan(bench.connection.ddl().unwrap(), &options);
        let plan = plan.unwrap();
        bench
            .run(Some(&opened), plan.clone())
            .unwrap_or_else(|error| panic!("{error}\n{plan}"));
        assert_eq!(bench.cell("select a from w"), "2", "{plan}");
        run(&server.session, "insert into t (id) values (2)");
        assert_eq!(bench.cell("select x from t where id = 2"), "1");
        assert!(fetch(&server.session, "select a from t").is_err());
    });
}

#[test]
fn partitions_and_foreign_keys_are_told_apart() {
    each("saving_partitions", |server| {
        let bench = Bench::new(
            server,
            "create table o (id int primary key); create table t (id int primary key, o int, \
             constraint f foreign key (o) references o (id))",
        );
        let table = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), bench.name("t"));
        let opened = bench.open(table);
        let mut design = TableDesign::open(opened.catalog.clone(), &bench.name("t")).unwrap();
        design.table.kind = RelationKind::PartitionedTable;
        design.table.partitions = Some("PARTITION BY HASH (id) PARTITIONS 2".into());
        let options = ChangeOptions {
            major: bench.connection.server().major,
            ..ChangeOptions::default()
        };
        let plan = design.plan(bench.connection.ddl().unwrap(), &options);
        let plan = plan.unwrap();
        let mut warnings = plan.steps.iter().flat_map(|step| &step.warnings);
        assert!(
            warnings.any(|warning| warning.to_string().contains("can't have foreign keys")),
            "{plan}"
        );
        assert!(bench.run(Some(&opened), plan).is_err());
    });
}

#[test]
fn a_trigger_that_misses_its_column_is_named() {
    each("saving_trigger", |server| {
        let bench = Bench::new(
            server,
            "create table t (id int primary key, a int, b int); \
             create trigger tr before insert on t for each row set new.A = 1",
        );
        let table = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), bench.name("t"));
        let opened = bench.open(table);
        let options = ChangeOptions {
            major: bench.connection.server().major,
            ..ChangeOptions::default()
        };
        let without = |column: usize| {
            let catalog = opened.catalog.clone();
            let mut design = TableDesign::open(catalog, &bench.name("t")).unwrap();
            design.names.remove(column);
            design.table.columns.remove(column);
            design
                .plan(bench.connection.ddl().unwrap(), &options)
                .unwrap()
        };
        let warns = |plan: &Plan| {
            let warnings = plan.steps.iter().flat_map(|step| &step.warnings);
            warnings
                .filter(|warning| warning.to_string().contains("trigger tr"))
                .count()
        };
        assert_eq!(warns(&without(2)), 0);
        let plan = without(1);
        assert_eq!(warns(&plan), 1, "{plan}");
        // It is true.
        bench.run(Some(&opened), plan).unwrap();
        assert!(fetch(&server.session, "insert into t (id) values (1)").is_err());
    });
}
