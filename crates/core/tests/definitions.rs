//! Saves definitions as text, and does the small things the tree offers.

mod common;

use common::{
    catalogs::read,
    run,
    shop::{SHOP, Shop, on_each},
};
use otterbase_core::{
    catalog::*,
    ddl::{
        Action, ApplyError, Baseline, Bound, ChangeOptions, Changed, Plan, TextPlan, TypeDesign,
        TypePart, definition, place_in_text, save_text,
    },
};

const MORE: &str = "
create function shop.twice(n int, extra text default 'x') returns int language plpgsql as $$
begin
  return n * 2;
end
$$;
create view shop.doubled as select id, shop.twice(id) as d from shop.orders;
create view shop.many as select * from shop.doubled where d > 0;
comment on function shop.twice is 'Doubles';
revoke execute on function shop.twice from public;
create procedure shop.clean(n int) language sql as 'delete from shop.lines where line = n';
create function shop.touch() returns trigger language plpgsql as 'begin return new; end';
create trigger touch before insert on shop.orders for each row execute function shop.touch();
comment on trigger touch on shop.orders is 'Touches';
alter table shop.orders disable trigger touch;
create rule quiet as on delete to shop.lines do instead nothing;
create materialized view shop.stored as select id, total from shop.orders;
create unique index stored_id on shop.stored (id);
create view shop.from_stored as select id from shop.stored;
create type shop.mood as enum ('good', 'bad', 'so so');
create table shop.moods (m shop.mood default 'good');
insert into shop.moods values ('bad');
create type shop.place as (street text, number int);
create sequence shop.counter;
";

fn view(name: &str) -> ObjectRef {
    ObjectRef::new(
        ObjectKind::Relation(RelationKind::View),
        ObjectName::new("shop", name),
    )
}

fn stored() -> ObjectRef {
    let kind = ObjectKind::Relation(RelationKind::MaterializedView);
    ObjectRef::new(kind, ObjectName::new("shop", "stored"))
}

fn routine(name: &str, signature: &str) -> ObjectRef {
    let kind = ObjectKind::Routine(RoutineKind::Function);
    ObjectRef::new(kind, ObjectName::new("shop", name)).with_detail(signature)
}

struct Opened<'a> {
    shop: &'a Shop<'a>,
    object: ObjectRef,
    catalog: std::sync::Arc<Catalog>,
}

impl<'a> Opened<'a> {
    fn new(shop: &'a Shop<'a>, object: ObjectRef) -> Self {
        let what = Introspect::with_dependents(&object);
        let catalog = read(&shop.server.databases[0].0, what).into();
        Self {
            shop,
            object,
            catalog,
        }
    }

    fn text(&self) -> String {
        let dialect = self.shop.server.admin.dialect();
        definition(dialect.ddl().unwrap(), &self.catalog, &self.object).unwrap()
    }

    fn plan(&self, text: &str) -> TextPlan {
        let options = self.options();
        let dialect = self.shop.server.admin.dialect();
        save_text(
            dialect,
            dialect.ddl().unwrap(),
            Some((&self.catalog, &self.object)),
            text,
            &options,
        )
        .unwrap()
    }

    fn options(&self) -> ChangeOptions {
        ChangeOptions {
            major: self.shop.server.major,
            ..ChangeOptions::default()
        }
    }

    fn run(&self, plan: Plan) -> Result<(), ApplyError> {
        let what = Introspect::with_dependents(&self.object);
        self.shop.run(
            plan,
            Some(Baseline {
                what,
                catalog: self.catalog.clone(),
            }),
        )
    }

    /// Replaces it, or whatever it takes.
    fn save(&self, text: &str) -> (bool, TextPlan) {
        let plan = self.plan(text);
        match self.run(plan.plan.clone()) {
            Ok(()) => (false, plan),
            Err(ApplyError::Failed { error, .. })
                if ["42P16", "42P13", "42809"].contains(&error.code.as_deref().unwrap()) =>
            {
                let whole = plan.otherwise.clone().unwrap();
                self.run(whole.clone())
                    .unwrap_or_else(|e| panic!("{e}\n{whole}"));
                (true, plan)
            }
            Err(error) => panic!("{error}\n{}", plan.plan),
        }
    }
}

#[test]
fn definitions_are_replaced() {
    on_each("text", |server| {
        let shop = Shop::new(server, &format!("{SHOP}{MORE}"));

        // A view that only gets a column stays, and one that loses a column
        // takes its dependents along, with their rights.
        let doubled = Opened::new(&shop, view("doubled"));
        let text = doubled.text();
        assert!(text.starts_with("CREATE VIEW shop.doubled AS"), "{text}");
        let (whole, _) = doubled.save(&text.replace("FROM shop", ", 1 as more FROM shop"));
        assert!(!whole);
        let totals = ObjectRef::new(
            ObjectKind::Relation(RelationKind::View),
            ObjectName::new("reports", "totals"),
        );
        let totals = Opened::new(&shop, totals);
        let (whole, plan) = totals.save(
            "create or replace view reports.totals as\nselect sum(total)::int as total, customer from shop.orders group by customer;",
        );
        assert!(whole);
        let recreated = plan.otherwise.unwrap();
        let recreated: Vec<_> = recreated
            .recreated()
            .iter()
            .map(|o| o.name.to_string())
            .collect();
        assert_eq!(recreated, ["reports.big", "reports.totals"]);
        assert_eq!(shop.value("select * from reports.big"), "1,500");
        assert_eq!(
            shop.value("select has_table_privilege('pg_monitor', 'reports.totals', 'select')"),
            "t"
        );

        // A function keeps its comment and rights, whatever is changed.
        let twice = Opened::new(&shop, routine("twice", "integer, text"));
        let text = twice.text();
        let (whole, _) = twice.save(&text.replace("n * 2", "n * 3"));
        assert!(!whole);
        assert_eq!(shop.value("select d from shop.many order by 1"), "3;6");
        let check = "select obj_description(oid, 'pg_proc'), has_function_privilege('pg_monitor', oid, 'execute') \
                     from pg_proc where proname in ('twice', 'thrice')";
        for (from, to, whole) in [
            ("extra text", "other text", true),
            ("shop.twice(n integer", "shop.thrice(n integer", false),
            ("shop.thrice(n integer", "shop.twice(n bigint", false),
            ("RETURNS integer", "RETURNS bigint", true),
        ] {
            let name =
                shop.value("select proname from pg_proc where proname in ('twice', 'thrice')");
            let signature = shop.value("select pg_get_function_identity_arguments(oid) from pg_proc where proname in ('twice', 'thrice')");
            let signature = if signature.contains("bigint") {
                "bigint, text"
            } else {
                "integer, text"
            };
            let opened = Opened::new(&shop, routine(&name, signature));
            let text = opened.text();
            assert!(text.contains(from), "{text}");
            let (was_whole, plan) = opened.save(&text.replace(from, to));
            assert_eq!(was_whole, whole, "{from}\n{}", plan.plan);
            assert_eq!(shop.value(check), "Doubles,f", "{from}");
            assert_eq!(shop.value("select count(*) from shop.many"), "2");
        }

        // Errors lead to the line in the text.
        let opened = Opened::new(&shop, routine("twice", "bigint, text"));
        let text = opened
            .text()
            .replace("return n * 3;", "return n * 3;\n  retur 4;");
        assert!(text.contains("retur 4"));
        let plan = opened.plan(&text).plan;
        let Err(ApplyError::Failed { step, error, .. }) = opened.run(plan.clone()) else {
            panic!()
        };
        let sql = &plan.steps[step.unwrap()].step.sql;
        let at = place_in_text(&text, sql, error.offset.unwrap()).unwrap();
        assert!(text[at..].starts_with("retur 4"), "{}", &text[at..]);

        // Always made again, with its index and the view on it.
        let opened = Opened::new(&shop, stored());
        let (_, plan) = opened.save(&opened.text().replace("total", "total, customer"));
        assert!(plan.otherwise.is_none());
        assert_eq!(
            shop.value("select count(*) from pg_indexes where indexname = 'stored_id'"),
            "1"
        );
        assert_eq!(
            shop.value("select count(customer) from shop.stored natural join shop.from_stored"),
            "2"
        );
    });
}

#[test]
fn triggers_and_rules_are_replaced() {
    on_each("text_parts", |server| {
        let shop = Shop::new(server, &format!("{SHOP}{MORE}"));
        let table = ObjectName::new("shop", "orders");
        let touch =
            |name: &str| ObjectRef::new(ObjectKind::Trigger, table.clone()).with_detail(name);
        let state = "select string_agg(concat_ws(' ', tgname, tgenabled, tgtype, obj_description(oid, 'pg_trigger')), ',') from pg_trigger where not tgisinternal";
        assert_eq!(shop.value(state), "touch D 7 Touches");
        let opened = Opened::new(&shop, touch("touch"));
        let text = opened.text();
        opened.save(&text.replace("BEFORE INSERT", "BEFORE UPDATE"));
        assert_eq!(shop.value(state), "touch D 19 Touches");
        let opened = Opened::new(&shop, touch("touch"));
        opened.save(&opened.text().replace("TRIGGER touch", "TRIGGER \"To'uch\""));
        assert_eq!(shop.value(state), "To'uch D 19 Touches");
        let rule =
            ObjectRef::new(ObjectKind::Rule, ObjectName::new("shop", "lines")).with_detail("quiet");
        let opened = Opened::new(&shop, rule);
        let (_, plan) = opened.save(&opened.text().replace("quiet", "silent"));
        assert_eq!(plan.object.detail.as_deref(), Some("silent"));
        assert_eq!(
            shop.value("select string_agg(rulename, ',') from pg_rules where schemaname = 'shop'"),
            "silent"
        );
    });
}

#[test]
fn text_that_makes_no_sense_is_refused() {
    on_each("text_wrong", |server| {
        let shop = Shop::new(server, &format!("{SHOP}{MORE}"));
        let dialect = server.admin.dialect();
        let opened = Opened::new(&shop, view("many"));
        let old = Some((&*opened.catalog, &opened.object));
        for text in [
            "",
            "-- nothing",
            "select 1",
            "drop view shop.many",
            "create view a as select 1; drop table b",
            "create function shop.a() returns int language sql as 'select 1'",
        ] {
            assert!(
                save_text(
                    dialect,
                    dialect.ddl().unwrap(),
                    old,
                    text,
                    &opened.options()
                )
                .is_err(),
                "{text}"
            );
        }
        assert!(
            save_text(
                dialect,
                dialect.ddl().unwrap(),
                None,
                "create view a as select 1",
                &opened.options()
            )
            .is_err()
        );
        let new = save_text(
            dialect,
            dialect.ddl().unwrap(),
            None,
            "create view shop.a as select 1;",
            &opened.options(),
        )
        .unwrap();
        shop.run(new.plan, None).unwrap();
        // It is already there, and nothing is replaced without asking.
        let new = save_text(
            dialect,
            dialect.ddl().unwrap(),
            None,
            "create view shop.a as select 1",
            &opened.options(),
        )
        .unwrap();
        assert!(shop.run(new.plan, None).is_err());
        // Somebody else was faster.
        run(
            shop.session(),
            "create or replace view shop.many as select id, d, 1 as x from shop.doubled where d > 0",
        );
        let plan = opened.plan(&opened.text().replace("0", "1"));
        assert!(matches!(opened.run(plan.plan), Err(ApplyError::Changed(_))));
    });
}

/// Only what happens inside of a schema matters to a change of it.
#[test]
fn a_schema_changes_while_others_work_elsewhere() {
    on_each("schema_busy", |server| {
        let shop = Shop::new(server, SHOP);
        let object = ObjectRef::schema("shop");
        let rename = |opened: &Opened, name: &str| {
            let new = ObjectName::new(name, "");
            let changed = Changed::rename(shop.ddl, &opened.catalog, &opened.object, &new);
            changed.unwrap().plan(shop.ddl, &opened.options()).unwrap()
        };
        let opened = Opened::new(&shop, object.clone());
        run(shop.session(), "create table reports.others (id int)");
        let role = format!("otterbase_schema_busy_{}", std::process::id());
        run(shop.session(), &format!("create role {role}"));
        let renamed = opened.run(rename(&opened, "store"));
        run(shop.session(), &format!("drop role {role}"));
        renamed.unwrap_or_else(|error| panic!("{error}"));

        let opened = Opened::new(&shop, ObjectRef::schema("store"));
        run(shop.session(), "create table store.others (id int)");
        let refused = opened.run(rename(&opened, "shop"));
        assert!(matches!(refused, Err(ApplyError::Changed(_))));
    });
}

#[test]
fn small_changes_and_types() {
    on_each("edits", |server| {
        let shop = Shop::new(server, &format!("{SHOP}{MORE}"));
        let run_plan = |object: &ObjectRef, make: &dyn Fn(&Opened) -> Changed| {
            let opened = Opened::new(&shop, object.clone());
            let plan = make(&opened).plan(shop.ddl, &opened.options()).unwrap();
            let steps = plan.steps.len();
            opened
                .run(plan.clone())
                .unwrap_or_else(|e| panic!("{e}\n{plan}"));
            steps
        };
        let table = ObjectName::new("shop", "orders");
        let orders = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), table.clone());
        let part =
            |kind: ObjectKind, name: &str| ObjectRef::new(kind, table.clone()).with_detail(name);

        // Renaming is one statement for each of them.
        for (object, name) in [
            (part(ObjectKind::Column, "note"), "re mark"),
            (part(ObjectKind::Constraint, "orders_pkey"), "Key"),
            (part(ObjectKind::Constraint, "positive"), "above"),
            (
                part(ObjectKind::ForeignKey, "orders_customer_fkey"),
                "buyer",
            ),
            (part(ObjectKind::Index, "by_note"), "by_remark"),
            (part(ObjectKind::Trigger, "touch"), "hit"),
            (view("doubled"), "Twofold"),
            (stored(), "kept"),
            (routine("twice", "integer, text"), "double"),
            (
                ObjectRef::new(ObjectKind::Sequence, ObjectName::new("shop", "counter")),
                "count",
            ),
            (
                ObjectRef::new(
                    ObjectKind::Type(DataTypeKind::Enum),
                    ObjectName::new("shop", "mood"),
                ),
                "feeling",
            ),
            (orders.clone(), "purchases"),
            (ObjectRef::schema("shop"), "store"),
        ] {
            let new = match object.kind {
                ObjectKind::Schema => ObjectName::new(name, ""),
                _ => ObjectName::new("shop", name),
            };
            let steps = run_plan(&object, &|opened| {
                Changed::rename(shop.ddl, &opened.catalog, &object, &new).unwrap()
            });
            assert_eq!(steps, 1, "{object:?}");
        }
        assert_eq!(
            shop.value("select \"re mark\" from store.purchases where id = 1"),
            "first"
        );
        assert_eq!(shop.value("select * from store.many"), "1,2;2,4");

        // Into another schema, owner, and comment.
        let purchases = ObjectRef::new(orders.kind, ObjectName::new("store", "purchases"));
        let moved = ObjectName::new("reports", "purchases");
        run_plan(&purchases, &|opened| {
            Changed::rename(shop.ddl, &opened.catalog, &purchases, &moved).unwrap()
        });
        let purchases = ObjectRef::new(orders.kind, moved);
        run_plan(&purchases, &|opened| {
            Changed::describe(
                &opened.catalog,
                &purchases,
                Some("pg_monitor"),
                Some(Some("It's".into())),
            )
            .unwrap()
        });
        assert_eq!(
            shop.value("select pg_get_userbyid(relowner), obj_description(oid) from pg_class where relname = 'purchases'"),
            "pg_monitor,It's"
        );

        // Labels are swapped, added in between, and removed.
        let feeling = ObjectName::new("store", "feeling");
        let object = ObjectRef::new(ObjectKind::Type(DataTypeKind::Enum), feeling.clone());
        run_plan(&object, &|opened| {
            let schema = opened.catalog.schema("store").unwrap();
            let mut design = TypeDesign::new(schema.data_type("feeling").unwrap().clone());
            design.parts[0].name = "bad".into();
            design.parts[1].name = "good".into();
            design.parts.insert(
                1,
                TypePart {
                    name: "it's".into(),
                    ..TypePart::default()
                },
            );
            assert_eq!(design.problem(), None);
            Changed::data_type(shop.ddl, &opened.catalog, Some(&feeling), "store", &design)
        });
        assert_eq!(
            shop.value("select enum_range(null::store.feeling)"),
            "{bad,it's,good,\"so so\"}"
        );
        assert_eq!(shop.value("select * from store.moods"), "good");
        run(shop.session(), "insert into store.moods default values");
        assert_eq!(shop.value("select * from store.moods"), "good;bad");

        // Fields of a type, and a new one.
        let place = ObjectName::new("store", "place");
        let object = ObjectRef::new(ObjectKind::Type(DataTypeKind::Composite), place.clone());
        run_plan(&object, &|opened| {
            let schema = opened.catalog.schema("store").unwrap();
            let mut design = TypeDesign::new(schema.data_type("place").unwrap().clone());
            design.data_type.name = "address".into();
            design.parts[0].name = "Road".into();
            design.parts.remove(1);
            design.parts.push(TypePart {
                name: "zip".into(),
                field: Field {
                    type_name: "varchar(9)".into(),
                    ..Field::default()
                },
                ..TypePart::default()
            });
            Changed::data_type(shop.ddl, &opened.catalog, Some(&place), "store", &design)
        });
        let fields = "select string_agg(attname || ' ' || format_type(atttypid, atttypmod), ',' order by attnum) from pg_attribute where attrelid = 'store.address'::regclass and not attisdropped";
        assert_eq!(shop.value(fields), "Road text,zip character varying(9)");
        let mut design = TypeDesign::default();
        design.data_type.name = "price".into();
        design.data_type.kind = DataTypeKind::Domain;
        design.data_type.domain = Some(Domain {
            base_type: "numeric(8,2)".into(),
            nullable: true,
            checks: vec![(String::new(), "CHECK (value > 0)".into())],
            ..Domain::default()
        });
        let new = Changed::data_type(shop.ddl, &Catalog::default(), None, "store", &design);
        let plan = new.plan(shop.ddl, &ChangeOptions::default()).unwrap();
        assert_eq!(plan.steps.len(), 1, "{plan}");
        shop.run(plan, None).unwrap();

        // A sequence.
        let count = ObjectName::new("store", "count");
        let object = ObjectRef::new(ObjectKind::Sequence, count.clone());
        run_plan(&object, &|opened| {
            let schema = opened.catalog.schema("store").unwrap();
            let sequence = Sequence {
                increment: 5,
                cycles: true,
                name: "steps".into(),
                ..schema.sequence("count").unwrap().clone()
            };
            Changed::sequence(shop.ddl, &opened.catalog, Some(&count), "store", sequence)
        });
        assert_eq!(
            shop.value("select nextval('store.steps'), nextval('store.steps')"),
            "1,6"
        );
    });
}

#[test]
fn actions_work() {
    on_each("actions", |server| {
        let shop = Shop::new(server, &format!("{SHOP}{MORE}"));
        let act = |action: Action| {
            let plan = Plan {
                steps: shop.ddl.act(&action),
                delimiter: None,
            };
            shop.run(plan.clone(), None)
                .unwrap_or_else(|e| panic!("{e}\n{plan}"));
        };
        let name = |name: &str| ObjectName::new("shop", name);
        let catalog = shop.catalog("orders");
        let orders = catalog.relation(&name("orders")).unwrap();
        for (to, rows) in [("Copy", false), ("co'py", true)] {
            act(Action::CopyTable {
                table: &name("orders"),
                relation: orders,
                to: &name(to),
                rows,
            });
        }
        assert_eq!(shop.value("select count(*) from shop.\"Copy\""), "0");
        run(
            shop.session(),
            "insert into shop.\"co'py\" (customer) values (1)",
        );
        assert_eq!(
            shop.value("select max(id), count(*) from shop.\"co'py\""),
            "3,3"
        );
        assert_eq!(shop.value("select count(*) from pg_constraint where contype = 'f' and conrelid = 'shop.\"Copy\"'::regclass"), "1");

        run(
            shop.session(),
            "create table shop.logs (at date, n int) partition by range (at); create table shop.old (at date, n int)",
        );
        let logs = name("logs");
        let range = |from: &str, to: &str| Bound::Range {
            from: from.into(),
            to: to.into(),
        };
        act(Action::CreatePartition {
            parent: &logs,
            name: &name("l1"),
            bound: &range("'2024-01-01'", "'2025-01-01'"),
            divided: "LIST (n)",
        });
        act(Action::CreatePartition {
            parent: &name("l1"),
            name: &name("l1a"),
            bound: &Bound::List("1, 2, NULL".into()),
            divided: "",
        });
        act(Action::AttachPartition {
            parent: &logs,
            name: &name("old"),
            bound: &range("MINVALUE", "'2024-01-01'"),
        });
        act(Action::DetachPartition {
            parent: &logs,
            name: &name("old"),
            concurrently: true,
        });
        act(Action::AttachPartition {
            parent: &logs,
            name: &name("old"),
            bound: &Bound::Default,
        });
        act(Action::DetachPartition {
            parent: &logs,
            name: &name("old"),
            concurrently: false,
        });
        run(
            shop.session(),
            "create table shop.h (n int) partition by hash (n)",
        );
        act(Action::CreatePartition {
            parent: &name("h"),
            name: &name("h0"),
            bound: &Bound::Hash {
                modulus: 2,
                remainder: 0,
            },
            divided: "",
        });
        assert_eq!(shop.value("select count(*) from pg_inherits"), "3");

        act(Action::Refresh {
            view: &name("stored"),
            concurrently: true,
        });
        act(Action::Refresh {
            view: &name("stored"),
            concurrently: false,
        });
        act(Action::Truncate {
            table: &name("orders"),
            restart: true,
            cascade: true,
        });
        assert_eq!(shop.value("select count(*) from shop.lines"), "0");
        let doubled = view("doubled");
        let kept = Plan {
            steps: shop.ddl.act(&Action::Drop {
                object: &doubled,
                cascade: false,
            }),
            delimiter: None,
        };
        assert!(shop.run(kept, None).is_err());
        act(Action::Drop {
            object: &doubled,
            cascade: true,
        });
        assert_eq!(shop.value("select to_regclass('shop.many')"), "null");

        act(Action::CreateSchema {
            name: "It's",
            owner: "",
        });
        act(Action::InstallExtension {
            name: "pg_trgm",
            schema: "It's",
            version: "1.5",
            cascade: true,
        });
        act(Action::UpdateExtension {
            name: "pg_trgm",
            version: "",
        });
        assert_eq!(
            shop.value("select extversion > '1.5' from pg_extension where extname = 'pg_trgm'"),
            "t"
        );
        let database = &format!("otterbase_design_{}'\"db", std::process::id());
        act(Action::CreateDatabase {
            name: database,
            owner: "",
            template: "template0",
            encoding: "UTF8",
        });
        let renamed = &format!("otterbase_design_{}_renamed", std::process::id());
        act(Action::RenameDatabase {
            name: database,
            to: renamed,
        });
        act(Action::CommentDatabase {
            name: renamed,
            comment: "It's",
        });
        let role = format!("otterbase_design_{}_{}", server.major, std::process::id());
        run(shop.session(), &format!("create role {role}"));
        act(Action::OwnDatabase {
            name: renamed,
            owner: &role,
        });
        let owner = "select datdba::regrole::text from pg_database where datname = ";
        assert_eq!(shop.value(&format!("{owner}'{renamed}'")), role);
        act(Action::DropDatabase {
            name: renamed,
            force: true,
        });
        run(shop.session(), &format!("drop role {role}"));
    });
}
