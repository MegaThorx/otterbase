use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui_kit::{Entity, TestAppContext, component::WindowExt as _};
use otterbase_core::{
    ConnectionProfile, Core, QueryEvent, Session,
    catalog::{ObjectKind, ObjectName, ObjectRef, RelationKind, VirtualKey},
    diagram::{Contents, Detail, Point},
    parse_url,
};
use otterbase_store::Store;
use uuid::Uuid;

use super::{
    DiagramDocument,
    document::{more_entries, target_entries},
    export::Format,
    open,
};
use crate::{
    features::{query::completion, usages, virtual_keys},
    registry::{Document as _, TreeNode},
    shell,
    state::{State, links},
    tests::{TestApp, connect_to},
    ui::{
        diagram::{DiagramView, Target, table_color},
        menus::outline,
    },
};

struct Tester {
    app: TestApp,
    connection: Uuid,
    schema: &'static str,
    session: Scratch,
    _core: Core,
}

/// Takes the schema away in the end, also if something fails.
struct Scratch {
    session: Session,
    drop: String,
}

impl std::ops::Deref for Scratch {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let query = self.session.execute(self.drop.as_str(), 1);
        let events = query.events();
        while events.recv_blocking().is_ok() {}
    }
}

fn run(session: &Session, sql: &str) {
    let query = session.execute(sql, 1);
    let events = query.events();
    while let Ok(event) = events.recv_blocking() {
        if let QueryEvent::Failed(error) = event {
            panic!("{error}\n{sql}");
        }
    }
}

const TABLES: &str = "create table customers (id int primary key, name varchar(20) not null);
    create table orders (id int primary key, customer_id int not null, note varchar(20),
        constraint orders_customer foreign key (customer_id) references customers (id));
    create table visits (id int primary key, customer_id int);
    create table notes (id int primary key);";

impl Tester {
    fn start(variable: &str, schema: &str, cx: &mut TestAppContext) -> Option<Self> {
        let Ok(url) = std::env::var(variable) else {
            eprintln!("skipped: {variable} is not set");
            return None;
        };
        // Others may run the same tests on this server right now.
        let schema: &'static str = format!("{schema}_{}", std::process::id()).leak();
        let core = Core::new().unwrap();
        let session = core.connect(&url).recv_blocking().unwrap().unwrap();
        let create = match url.starts_with("postgres") {
            true => format!(
                "drop schema if exists {schema} cascade; create schema {schema};
                 set search_path = {schema};"
            ),
            false => {
                format!("drop database if exists {schema}; create database {schema}; use {schema};")
            }
        };
        run(&session, &format!("{create} {TABLES}"));
        let drop = match url.starts_with("postgres") {
            true => format!("drop schema {schema} cascade"),
            false => format!("drop schema {schema}"),
        };
        let mut app = TestApp::start(Store::in_memory(), cx);
        let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
        let connection = connect_to(&mut app, profile);
        Some(Self {
            app,
            connection,
            schema,
            session: Scratch { session, drop },
            _core: core,
        })
    }

    fn table(&self, name: &str) -> ObjectName {
        ObjectName::new(self.schema, name)
    }

    fn open(&mut self, contents: Contents) -> Entity<DiagramDocument> {
        let id = self.connection;
        let wanted = contents.clone();
        self.app.update(|window, cx| open(id, contents, window, cx));
        // The tab before this one is ready already.
        self.app.wait(|_, cx| {
            let document = shell::active::<DiagramDocument>(cx);
            document.is_some_and(|document| document.read(cx).contents == wanted)
        });
        self.wait()
    }

    /// Until the diagram in the active tab is drawn.
    fn wait(&mut self) -> Entity<DiagramDocument> {
        self.app.wait(|_, cx| {
            let document = shell::active::<DiagramDocument>(cx);
            document.is_some_and(|document| document.read(cx).is_ready(cx))
        });
        self.app
            .update(|_, cx| shell::active::<DiagramDocument>(cx).unwrap())
    }

    fn look<T>(
        &mut self,
        document: &Entity<DiagramDocument>,
        look: impl FnOnce(&DiagramView) -> T,
    ) -> T {
        let view = self.app.update(|_, cx| document.read(cx).view.clone());
        self.app.update(|_, cx| look(view.read(cx)))
    }

    fn names(&mut self, document: &Entity<DiagramDocument>) -> Vec<String> {
        self.look(document, |view| {
            let tables = view.graph().tables.iter();
            tables.map(|table| table.name.name.clone()).collect()
        })
    }

    /// What the store has is written after a pause.
    fn keep(&mut self) {
        self.app.pass(Duration::from_secs(2));
        self.app.update(|_, _| {});
    }
}

/// From a schema to changes of the database, on every kind of server.
fn follows_the_database(variable: &str, cx: &mut TestAppContext) {
    let Some(mut t) = Tester::start(variable, "diagram_follows", cx) else {
        return;
    };
    let contents = Contents::schema(t.schema);
    let document = t.open(contents.clone());
    assert_eq!(
        t.names(&document),
        ["customers", "notes", "orders", "visits"]
    );
    let node = TreeNode::Object {
        connection: t.connection,
        object: ObjectRef::schema(t.schema),
    };
    assert_eq!(
        super::schema_of(&node),
        Some((t.connection, t.schema.to_owned()))
    );
    let links = t.look(&document, |view| view.graph().links.clone());
    assert_eq!(
        (links.len(), links[0].is_many, links[0].is_optional),
        (1, true, false)
    );

    // A new table moves no other, and a dropped one leaves the others.
    let before = t.look(&document, |view| view.drawing().spots());
    run(
        &t.session,
        "create table items (id int primary key, order_id int,
             foreign key (order_id) references orders (id));
         drop table notes;",
    );
    t.app
        .update(|_, cx| document.update(cx, |document, cx| document.refresh(cx)));
    let view = t.app.update(|_, cx| document.read(cx).view.clone());
    t.app.wait(|_, cx| {
        let view = view.read(cx);
        view.is_ready()
            && view
                .graph()
                .tables
                .iter()
                .any(|table| table.name.name == "items")
    });
    assert_eq!(
        t.names(&document),
        ["customers", "items", "orders", "visits"]
    );
    let after = t.look(&document, |view| view.drawing().spots());
    for name in ["customers", "orders", "visits"] {
        let name = t.table(name);
        assert_eq!(before[&name], after[&name]);
    }

    // The neighbors of one table only, in a tab of its own.
    let around = t.open(Contents::around(t.table("orders")));
    assert!(around != document);
    let near = t.names(&around);
    assert_eq!(near, ["customers", "items", "orders"]);
    // The same again leads to the same tab.
    let id = t.connection;
    t.app.update(|window, cx| open(id, contents, window, cx));
    t.app
        .wait(|_, cx| shell::active::<DiagramDocument>(cx) == Some(document.clone()));

    // A key that only Otterbase knows, drawn from column to column.
    let key = VirtualKey {
        table: t.table("visits"),
        columns: vec!["customer_id".into()],
        references: t.table("customers"),
        referenced_columns: vec!["id".into()],
    };
    t.app
        .update(|_, cx| virtual_keys::add(id, vec![key.clone()], cx));
    t.app.wait(|_, cx| {
        view.read(cx)
            .graph()
            .links
            .iter()
            .any(|link| link.is_virtual)
    });
    t.app.update(|_, cx| virtual_keys::remove(id, &key, cx));
    t.app.wait(|_, cx| {
        !view
            .read(cx)
            .graph()
            .links
            .iter()
            .any(|link| link.is_virtual)
    });
}

#[gpui_kit::test]
fn follows_postgres(cx: &mut TestAppContext) {
    follows_the_database("OTTERBASE_TEST_URL", cx);
}

#[gpui_kit::test]
fn follows_mysql(cx: &mut TestAppContext) {
    follows_the_database("OTTERBASE_TEST_MYSQL_URL", cx);
}

#[gpui_kit::test]
fn follows_mariadb(cx: &mut TestAppContext) {
    follows_the_database("OTTERBASE_TEST_MARIADB_URL", cx);
}

#[gpui_kit::test]
fn everything_is_there_after_a_restart(cx: &mut TestAppContext) {
    let Some(mut t) = Tester::start("OTTERBASE_TEST_URL", "diagram_restart", cx) else {
        return;
    };
    let (id, schema) = (t.connection, t.schema);
    let document = t.open(Contents::schema(schema));
    let orders = t.table("orders");
    let view = t.app.update(|_, cx| document.read(cx).view.clone());
    // Moved with the keys, given a color, and one taken out.
    t.app.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.reveal(&orders, cx);
            view.set_color(Some(3), cx);
            gpui_kit::Focusable::focus_handle(view, cx).focus(window, cx);
        });
    });
    let start = t.look(&document, |view| view.look().spots()[&orders]);
    t.app.press("alt-right");
    t.app.press("alt-down");
    t.app.wait(|_, cx| view.read(cx).is_ready());
    let moved = t.look(&document, |view| view.look().spots()[&orders]);
    assert_eq!(moved, Point::new(start.x + 20., start.y + 20.));
    let notes = t.table("notes");
    t.app.update(|_, cx| {
        document.update(cx, |document, cx| {
            document.change(|contents| contents.hide(notes), cx);
        });
        virtual_keys::add(
            id,
            vec![VirtualKey {
                table: ObjectName::new(schema, "visits"),
                columns: vec!["customer_id".into()],
                references: ObjectName::new(schema, "customers"),
                referenced_columns: vec!["id".into()],
            }],
            cx,
        );
    });
    t.app
        .wait(|_, cx| view.read(cx).graph().tables.len() == 3 && view.read(cx).is_ready());
    t.keep();

    let store = t.app.quit();
    let mut app = TestApp::start(store, &mut cx.new_app());
    // Nobody connected yet, but what the user made is known.
    app.wait(|_, cx| !links::keys(id, cx).is_empty());
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
    });
    t.app = app;
    let document = t.wait();
    assert_eq!(t.names(&document), ["customers", "orders", "visits"]);
    let (spots, colors, links) = t.look(&document, |view| {
        (
            view.look().spots().clone(),
            view.look().colors.clone(),
            view.graph().links.len(),
        )
    });
    assert_eq!((spots[&orders], colors[&orders], links), (moved, 3, 2));

    // Also if its tab was closed and the diagram is opened again.
    let place = t.app.update(|_, cx| links::place(id, cx).unwrap());
    let stored = t.app.store.diagrams().list(&place).recv_blocking().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].name, format!("Diagram: {schema}"));
    assert_eq!(stored[0].state["contents"]["hidden"][0]["name"], "notes");
}

#[gpui_kit::test]
fn details_search_and_files(cx: &mut TestAppContext) {
    let Some(mut t) = Tester::start("OTTERBASE_TEST_URL", "diagram_details", cx) else {
        return;
    };
    let document = t.open(Contents::schema(t.schema));
    let view = t.app.update(|_, cx| document.read(cx).view.clone());
    let rows = |t: &mut Tester| {
        t.look(&document, |view| {
            view.drawing()
                .cards
                .iter()
                .map(|card| card.rows.len())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(rows(&mut t), [2, 1, 3, 2]);
    t.app
        .update(|_, cx| view.update(cx, |view, cx| view.set_detail(Detail::Keys, cx)));
    t.app.wait(|_, cx| view.read(cx).is_ready());
    assert_eq!(rows(&mut t), [1, 1, 2, 1]);

    t.app
        .update(|window, cx| view.update(cx, |view, cx| view.focus_search(window, cx)));
    t.app.input("order");
    t.app.press("enter");
    let selected = t.look(&document, |view| view.selected().clone());
    assert_eq!(
        selected.into_iter().collect::<Vec<_>>(),
        [t.table("orders")]
    );

    let folder = tempfile::tempdir().unwrap();
    for (format, name) in [(Format::Svg, "a.svg"), (Format::Png, "a.png")] {
        let path = folder.path().join(name);
        let target = path.clone();
        t.app.update(|_, cx| {
            let view = view.read(cx);
            let (drawing, colors) = (view.drawing().clone(), view.file_colors(cx));
            let title = document.read(cx).title(cx);
            super::export::write(drawing, title, colors, format, target, cx);
        });
        t.app
            .wait(|_, cx| State::global(cx).jobs.read(cx).running().is_empty());
        let bytes = std::fs::read(&path).unwrap();
        match format {
            Format::Svg => assert!(String::from_utf8(bytes).unwrap().contains(">customer_id<")),
            Format::Png => assert_eq!(&bytes[1..4], b"PNG"),
        }
    }
}

/// Virtual keys are only for looking at: no statement may ever know them.
/// Saved diagrams have only the numbers of the colors.
#[gpui_kit::test]
fn colors_of_tables_keep_their_names(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let hues = app.update(|_, cx| [0, 2, 3].map(|color| table_color(color, cx).h * 360.));
    let [blue, teal, yellow] = hues;
    assert!((210. ..=250.).contains(&blue), "{blue}");
    assert!((165. ..=195.).contains(&teal), "{teal}");
    assert!((35. ..=60.).contains(&yellow), "{yellow}");
}

#[gpui_kit::test]
fn menus_are_short_and_keep_everything(cx: &mut TestAppContext) {
    let Some(mut t) = Tester::start("OTTERBASE_TEST_URL", "diagram_menus", cx) else {
        return;
    };
    let document = t.open(Contents::schema(t.schema));
    let orders = t.table("orders");
    let targets = [
        Target::Nothing,
        Target::Tables(orders.clone(), vec![orders]),
        Target::Link(t.look(&document, |view| view.graph().links[0].clone())),
    ];
    t.app.update(|_, cx| {
        let this = document.downgrade();
        let mut menus = vec![outline(more_entries(&this, cx))];
        menus.extend(targets.map(|target| outline(target_entries(&this, &target, cx))));
        for menu in &menus {
            let top = menu.iter().filter(|title| !title.starts_with(' ')).count();
            assert!((1..=7).contains(&top), "{menu:?}");
        }
        for title in ["Save as SVG…", "Save as PNG…", "Virtual keys…", "Rename…"] {
            assert!(menus[0].iter().any(|entry| entry == title), "{title}");
        }
    });
}

#[gpui_kit::test]
fn the_database_never_hears_of_virtual_keys(cx: &mut TestAppContext) {
    let Some(mut t) = Tester::start("OTTERBASE_TEST_URL", "diagram_secret", cx) else {
        return;
    };
    let id = t.connection;
    let document = t.open(Contents::schema(t.schema));
    let start = virtual_keys::Start {
        table: t.table("visits"),
        column: Some("customer_id".into()),
        references: Some(t.table("customers")),
        referenced_column: None,
    };
    t.app
        .update(|window, cx| virtual_keys::ask(id, start, window, cx));
    assert!(t.app.update(|window, cx| window.has_active_dialog(cx)));
    t.app.press("enter");
    t.app.wait(|_, cx| !links::keys(id, cx).is_empty());
    let view = t.app.update(|_, cx| document.read(cx).view.clone());
    t.app.wait(|_, cx| view.read(cx).graph().links.len() == 2);

    let schema = t.schema;
    let (real, linked) = t.app.update(|_, cx| {
        let real = State::global(cx).catalogs.read(cx).catalog(id).unwrap();
        (real, links::linked(id, cx).unwrap().catalog().clone())
    });
    // Completion knows how to join over it, and it counts as a usage.
    let sql = format!("select * from {schema}.visits v join {schema}.customers c on ");
    let scope = completion::Scope {
        connection: Some(id),
        ..completion::Scope::default()
    };
    let found = t
        .app
        .update(|_, cx| completion::find(scope, sql.as_str().into(), sql.len(), false, cx));
    let labels = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = labels.clone();
    t.app.update(|_, cx| {
        cx.spawn(async move |_| {
            let (items, _) = found.unwrap().await;
            seen.replace(items.into_iter().map(|item| item.label).collect());
        })
        .detach()
    });
    t.app.wait(|_, _| !labels.borrow().is_empty());
    let labels = labels.take();
    assert!(
        labels.iter().any(|label| label.contains("customer_id")),
        "{labels:?}"
    );
    let node = TreeNode::Object {
        connection: id,
        object: ObjectRef::new(
            ObjectKind::Relation(RelationKind::Table),
            t.table("customers"),
        ),
    };
    t.app.update(|window, cx| usages::find(&node, window, cx));
    t.app.wait(|_, cx| {
        let found = shell::tool::<usages::Usages>(cx).map(|tool| tool.read(cx).found());
        found.is_some_and(|found| found.contains(&"visits".to_owned()))
    });

    let visits = t.table("visits");
    assert!(real.relation(&visits).unwrap().foreign_keys.is_empty());
    assert_eq!(linked.relation(&visits).unwrap().foreign_keys.len(), 1);
    // The DDL is written from what the server says.
    let connection = t.app.update(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        connections.connection(id).cloned().unwrap()
    });
    let writer = connection.dialect().ddl().unwrap();
    let object = ObjectRef::schema(schema);
    let script = writer
        .create(&real, &object, Default::default())
        .unwrap()
        .to_string();
    assert!(script.contains("orders_customer") && !script.contains("Virtual"));
    assert_eq!(script.matches("FOREIGN KEY").count(), 1);
}
