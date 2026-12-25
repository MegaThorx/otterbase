use std::time::Duration;

use gpui_kit::{Entity, TestAppContext, component::WindowExt as _, test::TestWindowExt as _};
use otterbase_core::{
    ConnectionProfile, Core, QueryEvent, Session,
    catalog::ObjectName,
    driver,
    model::{Model, State as Side},
    parse_url,
};
use otterbase_store::Store;
use uuid::Uuid;

use super::{ModelDocument, What, files, of_database, open};
use crate::{
    features::{
        design::table::{self, Page},
        query::QueryEditor,
    },
    registry::{Document as _, commands},
    shell,
    tests::{TestApp, connect_to},
    ui::{diagram::DiagramEvent, menus::outline},
};

fn active(app: &mut TestApp) -> Entity<ModelDocument> {
    app.wait(|_, cx| {
        let tab = shell::active::<ModelDocument>(cx);
        tab.is_some_and(|tab| tab.read(cx).is_ready(cx))
    });
    app.update(|_, cx| shell::active::<ModelDocument>(cx).unwrap())
}

fn ready(app: &mut TestApp, tab: &Entity<ModelDocument>) {
    app.wait(|_, cx| tab.read(cx).is_ready(cx));
}

fn tables(app: &mut TestApp, tab: &Entity<ModelDocument>) -> Vec<String> {
    app.update(|_, cx| {
        let model = tab.read(cx).model().clone();
        model.tables().map(|(name, _)| name.name).collect()
    })
}

fn sheet(
    app: &mut TestApp,
    tab: &Entity<ModelDocument>,
    field: &'static str,
    change: fn(&mut table::Model),
) {
    app.wait(|_, cx| tab.read(cx).sheet().is_some());
    app.update(|window, cx| {
        let form = tab.read(cx).sheet().unwrap().read(cx).form.clone();
        form.update(cx, |form, cx| form.change(field, window, cx, change));
    });
    ready(app, tab);
}

fn run(app: &mut TestApp, command: &'static str) {
    app.update(|window, cx| commands::run(command, window, cx));
}

#[gpui_kit::test]
fn an_empty_model_offers_only_what_works(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(|window, cx| open(Model::new("postgres", "public"), None, window, cx));
    let tab = active(&mut app);
    let menu =
        |app: &mut TestApp| app.update(|_, cx| tab.update(cx, |tab, cx| outline(tab.more(cx))));
    let empty = menu(&mut app);
    run(&mut app, "model.table");
    ready(&mut app, &tab);
    let full = menu(&mut app);
    let top = |menu: &[String]| menu.iter().filter(|title| !title.starts_with(' ')).count();
    assert!(empty.len() < full.len(), "{empty:?} {full:?}");
    assert!(top(&full) <= 7, "{full:?}");
}

#[gpui_kit::test]
fn a_model_is_made_saved_and_comes_back(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(|window, cx| {
        open(
            Model::new("postgres", "public"),
            Some("Shop".into()),
            window,
            cx,
        );
    });
    let tab = active(&mut app);
    run(&mut app, "model.table");
    ready(&mut app, &tab);
    // The focus is in the field for the name, with its text selected or not.
    sheet(&mut app, &tab, "name", |model| {
        model.design.name.name = "customers".into();
    });
    run(&mut app, "model.table");
    sheet(&mut app, &tab, "name", |model| {
        model.design.name.name = "orders".into();
    });
    assert_eq!(tables(&mut app, &tab), ["customers", "orders"]);
    // Whoever is typing keeps the fields.
    app.pass(Duration::from_secs(1));
    app.update(|_, cx| assert!(tab.read(cx).sheet().is_some()));

    // A column that isn't finished says so and changes nothing.
    sheet(&mut app, &tab, "rows", |model| {
        model.page = Page::Columns;
        model.add(Page::Columns);
    });
    app.update(|_, cx| {
        let orders = ObjectName::new("public", "orders");
        let table = tab.read(cx).model().catalog.relation(&orders).cloned();
        assert_eq!(table.unwrap().columns.len(), 1);
    });
    sheet(&mut app, &tab, "customer", |model| {
        model.design.names[1] = "customer".into();
        model.design.table.columns[1].type_name = "bigint".into();
    });

    // A line in the diagram is a foreign key, whichever way it is drawn.
    let draw = |app: &mut TestApp, from: (&str, &str), to: (&str, Option<&str>)| {
        let event = DiagramEvent::Draw {
            from: (ObjectName::new("public", from.0), from.1.into()),
            to: (ObjectName::new("public", to.0), to.1.map(str::to_owned)),
        };
        let view = app.update(|_, cx| tab.read(cx).view.clone());
        app.update(|_, cx| view.update(cx, |_, cx| cx.emit(event)));
        ready(app, &tab);
    };
    draw(&mut app, ("customers", "id"), ("orders", Some("customer")));
    let links =
        |app: &mut TestApp| app.update(|_, cx| tab.read(cx).view.read(cx).graph().links.len());
    assert_eq!(links(&mut app), 1);

    run(&mut app, "model.undo");
    ready(&mut app, &tab);
    assert_eq!(links(&mut app), 0);
    run(&mut app, "model.redo");
    ready(&mut app, &tab);
    assert_eq!(links(&mut app), 1);

    // To a file, and to another one that somebody else has changed.
    let folder = std::env::temp_dir().join(format!("otterbase-model-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("shop.model.json");
    let to = path.clone();
    app.update(|_, cx| tab.update(cx, |tab, cx| tab.write_file(to, cx)));
    app.wait(|_, cx| tab.read(cx).file.is_some() && tab.read(cx).is_ready(cx));
    let text = std::fs::read_to_string(&path).unwrap();
    app.update(|_, cx| {
        let tab = tab.read(cx);
        assert_eq!(Model::from_text(&text).unwrap(), **tab.model());
        assert!(tab.closing(cx).is_none() && !tab.is_unsaved);
        assert_eq!(tab.title(cx), "shop");
    });
    sheet(&mut app, &tab, "comment", |model| {
        model.design.table.comment = Some("What was sold".into());
    });
    app.update(|_, cx| {
        assert!(tab.read(cx).closing(cx).unwrap().contains("aren't saved"));
        assert_eq!(tab.read(cx).title(cx), "shop •");
    });
    std::fs::write(&path, "something else").unwrap();
    run(&mut app, "model.save");
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.update(|window, cx| window.close_all_dialogs(cx));
    std::fs::write(&path, &text).unwrap();

    // What isn't saved survives a restart, too.
    let model = app.update(|_, cx| tab.read(cx).model().clone());
    let mut app = TestApp::start(app.quit(), &mut cx.new_app());
    let tab = active(&mut app);
    app.update(|_, cx| {
        assert_eq!(**tab.read(cx).model(), *model);
        assert!(tab.read(cx).is_unsaved);
    });
    // A file that is open already isn't opened twice.
    let again = path.clone();
    app.update(|window, cx| files::open(again, window, cx));
    app.update(|_, cx| assert_eq!(shell::all::<ModelDocument>(cx).len(), 1));

    run(&mut app, "model.script");
    app.wait(|_, cx| shell::active::<QueryEditor>(cx).is_some());
    app.update(|_, cx| {
        let tab = shell::active::<QueryEditor>(cx).unwrap();
        let text = tab.read(cx).editor.read(cx).value().to_string();
        assert!(text.contains("FOREIGN KEY"), "{text}");
    });
    std::fs::remove_dir_all(&folder).unwrap();
}

struct Setup {
    app: TestApp,
    id: Uuid,
    session: Session,
    schema: String,
    is_mysql: bool,
    _core: Core,
}

impl Setup {
    /// `None` without a server, or if tables can't be changed there.
    fn start(variable: &str, name: &str, cx: &mut TestAppContext) -> Option<Self> {
        let Ok(url) = std::env::var(variable) else {
            eprintln!("skipped: {variable} is not set");
            return None;
        };
        let (params, _) = parse_url(&url).unwrap();
        let ddl = driver::by_id(&params.driver).unwrap().dialect().ddl();
        if !ddl.is_some_and(|ddl| ddl.can_alter()) {
            return None;
        }
        let core = Core::new().unwrap();
        let session = core.connect(&url).recv_blocking().unwrap().unwrap();
        let schema = format!("model_{name}_{}", std::process::id());
        let mut app = TestApp::start(Store::in_memory(), cx);
        let id = connect_to(&mut app, ConnectionProfile::new(params));
        let this = Self {
            app,
            id,
            session,
            schema,
            is_mysql: !url.starts_with("postgres"),
            _core: core,
        };
        this.sql("create schema $s");
        Some(this)
    }

    fn sql(&self, sql: &str) {
        let sql = sql.replace("$s", &self.schema);
        let query = self.session.execute(&sql, 1);
        let events = query.events();
        while let Ok(event) = events.recv_blocking() {
            if let QueryEvent::Failed(error) = event {
                panic!("{error}\n{sql}");
            }
        }
    }

    fn differences(&mut self, tab: &Entity<ModelDocument>) -> Vec<(String, Side)> {
        let mut found = Vec::new();
        self.app.wait(|_, cx| {
            let Some(compare) = tab.read(cx).compare.clone() else {
                return false;
            };
            let Some(all) = compare.read(cx).found() else {
                return false;
            };
            found = all
                .iter()
                .map(|one| (one.object.name.name.clone(), one.state))
                .collect();
            true
        });
        found
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        if self.schema == "main" {
            return;
        }
        for schema in [self.schema.clone(), format!("{}_other", self.schema)] {
            let sql = match self.is_mysql {
                true => format!("drop database if exists {schema}"),
                false => format!("drop schema if exists {schema} cascade"),
            };
            let query = self.session.execute(&sql, 1);
            let events = query.events();
            while events.recv_blocking().is_ok() {}
        }
    }
}

fn both_sides_follow(variable: &str, cx: &mut TestAppContext) {
    let Some(mut t) = Setup::start(variable, "follow", cx) else {
        return;
    };
    t.sql(
        "create table $s.customers (id int primary key, name varchar(20) not null);
         create table $s.orders (id int primary key, customer_id int not null,
            constraint orders_customer foreign key (customer_id) references $s.customers (id));
         insert into $s.customers values (1, 'Ada')",
    );
    let (id, schema) = (t.id, t.schema.clone());
    let what = What::Schema(schema.clone());
    t.app.update(|window, cx| of_database(id, what, window, cx));
    let tab = active(&mut t.app);
    assert_eq!(tables(&mut t.app, &tab), ["customers", "orders"]);
    t.app
        .update(|window, cx| tab.update(cx, |tab, cx| tab.compare_with(id, window, cx)));
    assert_eq!(t.differences(&tab), []);

    // The model goes ahead, and the database follows without losing data.
    t.app
        .update(|window, cx| tab.update(cx, |tab, cx| tab.end_compare(window, cx)));
    let customers = ObjectName::new(schema.clone(), "customers");
    t.app.update(|_, cx| {
        let view = tab.read(cx).view.clone();
        view.update(cx, |view, cx| view.reveal(&customers, cx));
    });
    sheet(&mut t.app, &tab, "name name", |model| {
        model.design.names[1] = "full_name".into();
    });
    run(&mut t.app, "model.table");
    sheet(&mut t.app, &tab, "name", |model| {
        model.design.name.name = "parts".into();
    });
    t.app
        .update(|window, cx| tab.update(cx, |tab, cx| tab.compare_with(id, window, cx)));
    assert_eq!(
        t.differences(&tab),
        [
            ("customers".into(), Side::Different),
            ("parts".into(), Side::Missing)
        ]
    );
    // Whatever happens in other schemas meanwhile is none of our business.
    t.sql("create schema $s_other; create table $s_other.t (id int)");
    let compare = t.app.update(|_, cx| tab.read(cx).compare.clone().unwrap());
    t.app.update(|window, cx| {
        compare.update(cx, |compare, cx| compare.change_database(window, cx));
    });
    t.app.wait(|window, cx| window.has_active_dialog(cx));
    t.app.update(|window, cx| window.click("ok", cx));
    t.app.wait(|_, cx| compare.read(cx).is_running(cx));
    t.app.wait(|_, cx| !compare.read(cx).is_running(cx));
    assert_eq!(t.differences(&tab), []);
    t.sql("insert into $s.parts (id) values (1); select full_name from $s.customers");

    // Somebody changes the database, and the model follows.
    t.sql("alter table $s.orders add paid int; create table $s.notes (id int primary key)");
    t.app
        .update(|window, cx| tab.update(cx, |tab, cx| tab.compare_with(id, window, cx)));
    assert_eq!(
        t.differences(&tab),
        [
            ("notes".into(), Side::Extra),
            ("orders".into(), Side::Different)
        ]
    );
    let compare = t.app.update(|_, cx| tab.read(cx).compare.clone().unwrap());
    // Only what differs is chosen, not what the model knows nothing about.
    t.app.update(|window, cx| {
        compare.update(cx, |compare, cx| compare.change_model(window, cx));
    });
    t.app.wait(|_, cx| compare.read(cx).found().is_some());
    assert_eq!(t.differences(&tab), [("notes".into(), Side::Extra)]);
    t.app.update(|_, cx| {
        let model = tab.read(cx).model().clone();
        let orders = model
            .catalog
            .relation(&ObjectName::new(schema.clone(), "orders"));
        assert!(orders.unwrap().column("paid").is_some());
    });
}

#[gpui_kit::test]
fn follows_postgres(cx: &mut TestAppContext) {
    both_sides_follow("OTTERBASE_TEST_URL", cx);
}

#[gpui_kit::test]
fn follows_mysql(cx: &mut TestAppContext) {
    both_sides_follow("OTTERBASE_TEST_MYSQL_URL", cx);
}

#[gpui_kit::test]
fn follows_mariadb(cx: &mut TestAppContext) {
    both_sides_follow("OTTERBASE_TEST_MARIADB_URL", cx);
}

/// Needs no server.
#[gpui_kit::test]
fn follows_a_database_file(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.db");
    std::fs::write(&path, "").unwrap();
    let url = path.to_str().unwrap();
    let core = Core::new().unwrap();
    let session = core.connect(url).recv_blocking().unwrap().unwrap();
    let mut app = TestApp::start(Store::in_memory(), cx);
    let params = parse_url(url).unwrap().0;
    let id = connect_to(&mut app, ConnectionProfile::new(params));
    let mut t = Setup {
        app,
        id,
        session,
        schema: "main".into(),
        is_mysql: true,
        _core: core,
    };
    t.sql(
        "create table customers (id integer primary key, name text not null);
         create table orders (id integer primary key,
            customer_id int not null references customers);
         create index by_customer on orders (customer_id);
         insert into customers values (1, 'Ada'), (2, 'Bob'); insert into orders values (7, 2)",
    );
    t.app
        .update(|window, cx| of_database(id, What::Schema("main".into()), window, cx));
    let tab = active(&mut t.app);
    assert_eq!(tables(&mut t.app, &tab), ["customers", "orders"]);
    let compare = |t: &mut Setup| {
        t.app
            .update(|window, cx| tab.update(cx, |tab, cx| tab.compare_with(id, window, cx)));
        t.differences(&tab)
    };
    assert_eq!(compare(&mut t), []);

    t.app
        .update(|window, cx| tab.update(cx, |tab, cx| tab.end_compare(window, cx)));
    t.app.update(|_, cx| {
        let view = tab.read(cx).view.clone();
        let customers = ObjectName::new("main", "customers");
        view.update(cx, |view, cx| view.reveal(&customers, cx));
    });
    sheet(&mut t.app, &tab, "name name", |model| {
        model.design.names[1] = "full_name".into();
    });
    run(&mut t.app, "model.table");
    sheet(&mut t.app, &tab, "name", |model| {
        model.design.name.name = "parts".into();
    });
    let changed = [
        ("customers".into(), Side::Different),
        ("parts".into(), Side::Missing),
    ];
    assert_eq!(compare(&mut t), changed);
    let compared = t.app.update(|_, cx| tab.read(cx).compare.clone().unwrap());
    t.app.update(|window, cx| {
        compared.update(cx, |compare, cx| compare.change_database(window, cx));
    });
    t.app.wait(|window, cx| window.has_active_dialog(cx));
    t.app.update(|window, cx| window.click("ok", cx));
    t.app.wait(|_, cx| compared.read(cx).is_running(cx));
    t.app.wait(|_, cx| !compared.read(cx).is_running(cx));
    assert_eq!(t.differences(&tab), []);
    // Nothing went missing, and everything still belongs together.
    t.sql(
        "create table proof (a check (a));
         insert into proof select count(*) = 2 and max(full_name) = 'Bob' from customers;
         insert into proof select count(*) = 1 from orders join customers c on c.id = customer_id;
         insert into proof select count(*) = 0 from pragma_foreign_key_check;
         drop table proof; insert into parts (id) values (1)",
    );
}
