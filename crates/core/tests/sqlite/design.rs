//! Changes that people make, and what must not happen to anything else.

use std::sync::Arc;

use otterbase_core::{
    catalog::*,
    ddl::{ApplyError, Baseline, ChangeOptions, Changed, Plan, TableDesign, Warning, apply},
};

use crate::{File, common::block_on};

const SHOP: &str = "
create table customers (
    id integer primary key autoincrement, -- given out once
    name text not null collate nocase,    -- as they wrote it
    /* old */ code varchar(10),
    since text default current_timestamp
);
create table orders (
    id integer primary key,
    customer_id integer not null references customers (id) on delete cascade,
    total numeric default (1 + 1) check (total >= 0)
);
create index by_code on customers (code) where code is not null; -- few
create view names as select id, name from customers;
create trigger log_name after update of name on customers begin
    update orders set total = total; -- nothing
end;
create table notes (note);
insert into customers (id, name, code) values (3, 'Ada', '007'), (7, 'Bo', null), (9, 'Cy', 'x');
delete from customers where id = 9;
insert into orders values (1, 3, 10), (2, 7, 2.5);
";

struct Shop {
    file: File,
}

impl Shop {
    fn new(sql: &str) -> Self {
        Self {
            file: File::new(sql),
        }
    }

    fn what(table: &str) -> Introspect {
        Introspect {
            schemas: Schemas::Named(vec!["main".into()]),
            definitions: true,
            only: Some(ObjectRef::new(
                ObjectKind::Relation(RelationKind::Table),
                ObjectName::new("main", table),
            )),
            dependents: true,
            ..Introspect::default()
        }
    }

    fn open(&self, table: &str) -> TableDesign {
        let read = self.file.connection.introspect(Self::what(table));
        let catalog = Arc::new(read.recv_blocking().unwrap().unwrap());
        TableDesign::open(catalog, &ObjectName::new("main", table)).unwrap()
    }

    fn plan(&self, design: &TableDesign) -> Plan {
        let ddl = self.file.connection.ddl().unwrap();
        assert_eq!(design.problems(ddl), []);
        design.plan(ddl, &ChangeOptions::default()).unwrap()
    }

    fn run(&self, design: &TableDesign, plan: Plan) -> Result<(), ApplyError> {
        let baseline = design.baseline.clone().map(|catalog| Baseline {
            what: Self::what(&design.original.name),
            catalog,
        });
        block_on(apply(&self.file.connection, plan, baseline).finish()).map(|_| ())
    }

    fn values(&self, sql: &str) -> Vec<String> {
        let db = self.file.other();
        let mut statement = db.prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn sql(&self, name: &str) -> String {
        let sql = format!("select sql from sqlite_schema where name = '{name}'");
        self.values(&sql).remove(0)
    }
}

fn place(design: &TableDesign, name: &str) -> usize {
    design.names.iter().position(|other| other == name).unwrap()
}

fn sqls(plan: &Plan) -> Vec<&str> {
    plan.steps
        .iter()
        .map(|step| step.step.sql.as_str())
        .collect()
}

#[test]
fn a_rebuild_takes_everything_along() {
    let shop = Shop::new(SHOP);
    let others = ["orders", "names", "log_name", "by_code"].map(|name| shop.sql(name));
    let mut design = shop.open("customers");
    let code = place(&design, "code");
    design.table.columns[code].type_name = "integer".into();
    let plan = shop.plan(&design);
    let warnings: Vec<_> = plan.steps.iter().flat_map(|step| &step.warnings).collect();
    assert!(
        warnings
            .iter()
            .any(|w| matches!(w, Warning::LosesData(text) if text.contains("007"))),
        "{warnings:?}"
    );
    shop.run(&design, plan).unwrap();

    // No order went with the customers, though it would in a plain `drop`.
    assert_eq!(
        shop.values("select id || ' ' || total from orders"),
        ["1 10", "2 2.5"]
    );
    assert_eq!(
        shop.values("select id || name || coalesce(typeof(code) || code, '') from customers"),
        ["3Adainteger7", "7Bo"]
    );
    assert_eq!(
        others,
        ["orders", "names", "log_name", "by_code"].map(|name| shop.sql(name))
    );
    // Comments and spaces stay.
    let sql = shop.sql("customers");
    let old = SHOP.trim_start().split(';').next().unwrap();
    let wanted = old
        .replacen("create table", "CREATE TABLE", 1)
        .replace("varchar(10)", "integer");
    assert_eq!(sql, wanted);
    // 9 was given out already.
    let db = shop.file.other();
    db.execute_batch("insert into customers (name) values ('Di')")
        .unwrap();
    assert_eq!(
        shop.values("select id || name from customers where id > 7"),
        ["10Di"]
    );
    assert!(!shop.open("customers").is_changed());
}

#[test]
fn small_changes_need_no_new_table() {
    let shop = Shop::new(SHOP);
    let mut design = shop.open("customers");
    let ix = place(&design, "name");
    design.names[ix] = "full name".into();
    design.name.name = "people".into();
    design.add_column(9);
    let last = design.names.len() - 1;
    design.names[last] = "born".into();
    let since = place(&design, "since");
    design.table.columns[since].nullable = false;
    let plan = shop.plan(&design);
    let script = plan.to_string();
    assert!(!script.contains("CREATE TABLE"), "{script}");
    assert_eq!(plan.steps.len(), 4, "{script}");
    shop.run(&design, plan).unwrap();
    assert_eq!(
        shop.values("select \"full name\" from people"),
        ["Ada", "Bo"]
    );
    // SQLite gives the column of the view the new name as well.
    assert_eq!(
        shop.values("select \"full name\" from names"),
        ["Ada", "Bo"]
    );
    assert!(
        shop.sql("orders")
            .contains("references \"people\" (id) on delete cascade")
    );
    assert!(shop.sql("people").contains("-- given out once"));
}

#[test]
fn what_would_break_references_is_taken_back() {
    let shop = Shop::new(SHOP);
    // One leads nowhere already, which isn't this change's fault.
    let db = shop.file.other();
    db.execute_batch("pragma foreign_keys = off; insert into orders values (3, 99, 1)")
        .unwrap();
    let mut design = shop.open("orders");
    let ix = place(&design, "total");
    design.move_column(shop.file.connection.ddl().unwrap(), ix, 0);
    let plan = shop.plan(&design);
    shop.run(&design, plan).unwrap();
    assert_eq!(
        shop.values("select cast(total as text) from orders"),
        ["10", "2.5", "1"]
    );
    assert!(
        shop.sql("orders").contains("(1 + 1) check (total >= 0),"),
        "{}",
        shop.sql("orders")
    );

    // A key to notes, which has no rows.
    db.execute_batch("create unique index one_note on notes (note)")
        .unwrap();
    let mut design = shop.open("orders");
    design.table.foreign_keys.push(ForeignKey {
        name: "to_notes".into(),
        columns: vec!["id".into()],
        references: ObjectName::new("main", "notes"),
        referenced_columns: vec!["note".into()],
        ..ForeignKey::default()
    });
    let before = shop.sql("orders");
    let plan = shop.plan(&design);
    let error = shop.run(&design, plan).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("would refer to rows that aren't there"),
        "{error}"
    );
    let ApplyError::Failed { applied, .. } = error else {
        panic!()
    };
    assert_eq!(applied, 0);
    assert_eq!(shop.sql("orders"), before);
    assert_eq!(shop.values("select cast(id as text) from orders").len(), 3);
}

#[test]
fn somebody_else_was_faster() {
    let shop = Shop::new(SHOP);
    let mut design = shop.open("notes");
    design.table.columns[0].type_name = "text".into();
    let plan = shop.plan(&design);
    assert!(sqls(&plan)[0].contains("foreign_keys"));
    let db = shop.file.other();
    db.execute_batch("alter table notes add column more")
        .unwrap();
    let error = shop.run(&design, plan).unwrap_err();
    assert!(matches!(error, ApplyError::Changed(_)), "{error:?}");
    assert_eq!(shop.sql("notes"), "CREATE TABLE notes (note, more)");
}

#[test]
fn a_new_table_is_made() {
    let shop = Shop::new("");
    let mut design = TableDesign::create("main");
    let ddl = shop.file.connection.ddl().unwrap();
    assert_ne!(design.problems(ddl), []);
    design.name.name = "my table".into();
    design.names[0] = "id".into();
    design.table.columns[0].type_name = "integer".into();
    design.add_column(1);
    design.names[1] = "what".into();
    let key = design.table.columns[0].name.clone();
    design.table.constraints.push(Constraint {
        kind: ConstraintKind::PrimaryKey,
        columns: vec![key],
        unnamed: true,
        ..Constraint::default()
    });
    design.define_constraint(ddl, 0);
    design.table.options.push("strict".into());
    assert_eq!(
        design
            .problems(ddl)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "The type of what has to be integer, real, text, blob, or any, because the table is \
          strict."
        ]
    );
    design.table.options.clear();
    let plan = shop.plan(&design);
    assert_eq!(
        sqls(&plan),
        ["CREATE TABLE \"my table\" (\n    id integer PRIMARY KEY,\n    what\n)"]
    );
    shop.run(&design, plan).unwrap();
}

#[test]
fn parts_get_other_names_or_go() {
    let shop = Shop::new(SHOP);
    let ddl = shop.file.connection.ddl().unwrap();
    let catalog = |table: &str| shop.open(table).baseline.unwrap();
    let play = |changed: Changed| {
        let plan = changed.plan(ddl, &ChangeOptions::default()).unwrap();
        let script = plan.to_string();
        block_on(apply(&shop.file.connection, plan, None).finish())
            .unwrap_or_else(|e| panic!("{e}\n{script}"));
    };
    let part = |table: &str, kind, name: &str| {
        ObjectRef::new(kind, ObjectName::new("main", table)).with_detail(name)
    };
    for (kind, old, new) in [
        (ObjectKind::Index, "by_code", "by code"),
        (ObjectKind::Trigger, "log_name", "log"),
        (ObjectKind::Column, "name", "called"),
    ] {
        let object = part("customers", kind, old);
        let name = ObjectName::new("main", new);
        play(Changed::rename(ddl, &catalog("customers"), &object, &name).unwrap());
    }
    assert_eq!(
        shop.sql("by code"),
        "CREATE INDEX \"by code\" on customers (code) where code is not null"
    );
    let log = shop.sql("log").replace('"', "");
    assert!(
        log.contains("after update of called on customers begin"),
        "{log}"
    );

    // A check and a foreign key have no names that SQLite knows.
    let catalog = shop.open("orders").baseline.unwrap();
    let orders = catalog
        .relation(&ObjectName::new("main", "orders"))
        .unwrap();
    let check = orders
        .constraints
        .iter()
        .find(|c| c.kind == ConstraintKind::Check)
        .unwrap();
    let object = part("orders", ObjectKind::Constraint, &check.name);
    play(Changed::without(ddl, &catalog, &object).unwrap().unwrap());
    let key = part(
        "orders",
        ObjectKind::ForeignKey,
        &orders.foreign_keys[0].name,
    );
    let catalog = shop.open("orders").baseline.unwrap();
    play(Changed::without(ddl, &catalog, &key).unwrap().unwrap());
    assert_eq!(
        shop.sql("orders"),
        "CREATE TABLE orders (\n    id integer primary key,\n    customer_id integer not null,\n    \
         total numeric default (1 + 1)\n)"
    );
    // An index and a view need it.
    let column = part("customers", ObjectKind::Column, "called");
    let catalog = shop.open("customers").baseline.unwrap();
    let error = Changed::without(ddl, &catalog, &column)
        .unwrap()
        .unwrap_err();
    assert!(error.contains("names"), "{error}");
    let column = part("customers", ObjectKind::Column, "code");
    play(Changed::without(ddl, &catalog, &column).unwrap().unwrap());
    assert_eq!(shop.values("select count(*) || '' from orders"), ["2"]);
}
