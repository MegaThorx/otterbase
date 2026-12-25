use std::{sync::Arc, time::Duration};

use gpui_kit::{App, TestAppContext, Window, test::TestWindowExt as _};
use otterbase_core::{ConnectionProfile, Environment, catalog::*, parse_url};
use otterbase_store::{Folder, Store};
use uuid::Uuid;

use super::{
    ObjectTree, memory,
    memory::Memory,
    rows::{self, Entry, Row, Source, View, Want},
};
use crate::{
    registry::TreeNode,
    shell,
    state::{State, connections::ConnectionState},
    tests::{TestApp, connect},
    ui::menus::outline,
};

const ID: Uuid = Uuid::from_u128(1);

fn table(name: &str) -> Relation {
    Relation {
        name: name.into(),
        columns: vec![Column {
            name: "id".into(),
            type_name: "integer".into(),
            ..Column::default()
        }],
        ..Relation::default()
    }
}

fn catalog() -> Catalog {
    let mut parent = table("orders");
    parent.kind = RelationKind::PartitionedTable;
    let mut child = table("orders_1");
    child.partition_of = Some(Partition {
        parent: ObjectName::new("shop", "orders"),
        bound: "DEFAULT".into(),
    });
    let routine = |signature: &str| Routine {
        name: "add".into(),
        signature: signature.into(),
        ..Routine::default()
    };
    let shop = Schema {
        name: "shop".into(),
        loaded: true,
        relations: vec![table("Customers"), parent, child],
        routines: vec![routine("integer"), routine("text")],
        ..Schema::default()
    };
    let system = Schema {
        name: "pg_catalog".into(),
        system: true,
        ..Schema::default()
    };
    let unread = Schema {
        name: "unread".into(),
        ..Schema::default()
    };
    let server = ServerObjects {
        current_database: "shop".into(),
        databases: vec![
            Database {
                name: "other".into(),
                ..Database::default()
            },
            Database {
                name: "shop".into(),
                ..Database::default()
            },
        ],
        ..ServerObjects::default()
    };
    Catalog {
        schemas: vec![system.into(), shop.into(), unread.into()],
        server: Some(server.into()),
    }
}

fn source() -> Source {
    Source {
        id: ID,
        name: "mine".into(),
        color: None,
        environment: Environment::Unspecified,
        state: ConnectionState::Open,
        catalog: Some(Arc::new(catalog())),
        is_reading_schema: Box::new(|_| false),
        is_reading_server: false,
        databases: Vec::new(),
    }
}

fn entry() -> Entry {
    Entry::Connection(Box::new(source()))
}

/// Opens the way to the object and what is in it.
fn show(view: &mut View, object: &ObjectRef) -> u64 {
    let catalog = catalog();
    let schema = catalog.schema(&object.name.schema);
    let (path, row) = memory::path(ID, ID, object, schema.map(|schema| &**schema));
    let mut memory = Memory {
        toggled: std::mem::take(&mut view.toggled),
    };
    for (id, at_first) in path {
        memory.set_expanded(id, at_first, true);
    }
    view.toggled = memory.toggled;
    row
}

fn lines(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| format!("{}{}", "  ".repeat(row.depth), row.label))
        .collect()
}

fn relation(name: &str) -> ObjectRef {
    ObjectRef::new(
        ObjectKind::Relation(RelationKind::Table),
        ObjectName::new("shop", name),
    )
}

#[test]
fn only_what_is_expanded_has_rows() {
    let mut view = View::default();
    assert_eq!(lines(&rows::build(&[entry()], &view).rows), ["mine"]);
    show(&mut view, &relation("Customers"));
    let built = rows::build(&[entry()], &view);
    assert_eq!(
        lines(&built.rows),
        [
            "mine",
            "  shop",
            "    Tables",
            "      Customers",
            "      orders",
            "    Functions",
            "  unread",
            "  Databases",
        ]
    );
    assert!(built.wants.is_empty());
    // What is expanded and unknown has to be read.
    show(
        &mut view,
        &ObjectRef::new(ObjectKind::Sequence, ObjectName::new("unread", "x")),
    );
    let built = rows::build(&[entry()], &view);
    assert_eq!(built.wants, [Want::Schema(ID, "unread".into())]);
}

#[test]
fn every_object_is_where_its_path_leads() {
    let name = |name: &str| ObjectName::new("shop", name);
    let function = ObjectKind::Routine(RoutineKind::Function);
    for object in [
        ObjectRef::schema("shop"),
        relation("Customers"),
        relation("orders_1"),
        ObjectRef::new(ObjectKind::Column, name("Customers")).with_detail("id"),
        ObjectRef::new(ObjectKind::Column, name("orders_1")).with_detail("id"),
        ObjectRef::new(function, name("add")).with_detail("text"),
        ObjectRef::server(ObjectKind::Database, "other"),
    ] {
        let mut view = View::default();
        let id = show(&mut view, &object);
        let built = rows::build(&[entry()], &view);
        let row = built.rows.iter().find(|row| row.id == id);
        let row = row.unwrap_or_else(|| panic!("{object:?}\n{:#?}", lines(&built.rows)));
        let node = Some(TreeNode::Object {
            connection: ID,
            object: object.clone(),
        });
        assert_eq!(row.node, node);
        // No two rows can be mistaken for each other.
        let mut ids: Vec<_> = built.rows.iter().map(|row| row.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), built.rows.len());
    }
}

#[test]
fn the_filter_finds_names_wherever_they_are() {
    let filter = |words: &[&str]| {
        let view = View {
            filter: words.iter().map(|word| (*word).to_owned()).collect(),
            ..View::default()
        };
        lines(&rows::build(&[entry()], &view).rows)
    };
    assert_eq!(
        filter(&["cust"]),
        ["mine", "  shop", "    Tables", "      Customers"]
    );
    assert_eq!(
        filter(&["rs", "1"]),
        ["mine", "  shop", "    Tables", "      orders_1"]
    );
    assert_eq!(filter(&["unr"]), ["mine", "  unread"]);
    assert!(filter(&["nowhere"]).is_empty());
    assert_eq!(View::default().matches("x"), None);
}

#[test]
fn system_schemas_are_hidden_at_first() {
    let mut view = View::default();
    show(&mut view, &relation("Customers"));
    let has_system = |view: &View| {
        let rows = rows::build(&[entry()], view).rows;
        rows.iter().any(|row| row.label == "pg_catalog")
    };
    assert!(!has_system(&view));
    view.system = true;
    assert!(has_system(&view));
}

#[test]
fn folders_are_open_at_first() {
    let folder = |id, name: &'static str, entries| Entry::Folder {
        id: Uuid::from_u128(id),
        name: name.into(),
        entries,
    };
    let shop = folder(11, "Shop", vec![entry()]);
    let entries = [
        folder(10, "Work", vec![shop, folder(12, "New", vec![])]),
        folder(13, "Old", vec![]),
    ];
    let mut view = View::default();
    show(&mut view, &ObjectRef::schema("shop"));
    assert_eq!(
        lines(&rows::build(&entries, &view).rows),
        [
            "Work",
            "  Shop",
            "    mine",
            "      shop",
            "      unread",
            "      Databases",
            "  New",
            "    Empty",
            "Old",
            "  Empty",
        ]
    );
    view.toggled.insert(rows::folder_id(Uuid::from_u128(11)));
    let built = rows::build(&entries, &view);
    assert_eq!(lines(&built.rows)[..3], ["Work", "  Shop", "  New"]);
    // What is found shows even in a closed folder.
    view.filter = vec!["cust".into()];
    assert_eq!(
        lines(&rows::build(&entries, &view).rows),
        [
            "Work",
            "  Shop",
            "    mine",
            "      shop",
            "        Tables",
            "          Customers"
        ]
    );
    view.filter = vec!["old".into()];
    assert_eq!(lines(&rows::build(&entries, &view).rows), ["Old"]);
}

#[gpui_kit::test]
fn folders_have_no_connection(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let profile = |name: &str| {
        let mut profile = ConnectionProfile::new(parse_url("postgres://a@localhost/b").unwrap().0);
        profile.name = name.into();
        profile
    };
    let (inside, outside) = (profile("Inside"), profile("Outside"));
    let (inside_id, outside_id) = (inside.id, outside.id);
    let work = Folder {
        id: Uuid::new_v4(),
        parent: None,
        name: "Work".into(),
    };
    let work_id = work.id;
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            connections.save_folder(work, cx);
            connections.save(inside, cx);
            connections.save(outside, cx);
            connections.move_connection(inside_id, Some(work_id), None, cx);
        });
    });
    let shown = |app: &mut TestApp| {
        app.update(|_, cx| {
            let tree = shell::tool::<ObjectTree>(cx).unwrap().read(cx);
            let active = State::global(cx).connections.read(cx).active();
            let selected = tree.selected_node().cloned();
            (lines(&tree.rows), selected, active)
        })
    };
    app.press("ctrl-shift-e");
    app.press("end");
    let (rows, selected, active) = shown(&mut app);
    assert_eq!(rows, ["Work", "  Inside", "Outside"]);
    assert_eq!(selected, Some(TreeNode::Connection(outside_id)));
    assert_eq!(active, Some(outside_id));
    // Passing over the folder changes nothing.
    app.press("home");
    let (_, selected, active) = shown(&mut app);
    assert_eq!(selected, Some(TreeNode::Folder(work_id)));
    assert_eq!(active, Some(outside_id));
    app.press("down");
    assert_eq!(shown(&mut app).2, Some(inside_id));
    // The selection goes along if another connection becomes the active one.
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.set_active(outside_id, cx));
    });
    let (_, selected, active) = shown(&mut app);
    assert_eq!(selected, Some(TreeNode::Connection(outside_id)));
    assert_eq!(active, Some(outside_id));

    app.press("home");
    app.press("left");
    assert_eq!(shown(&mut app).0, ["Work", "Outside"]);
    let mut app = TestApp::start(app.quit(), &mut cx.new_app());
    app.wait(|_, cx| {
        let tree = shell::tool::<ObjectTree>(cx).unwrap();
        lines(&tree.read(cx).rows) == ["Work", "Outside"]
    });
}

/// Without OTTERBASE_TEST_URL there is nothing to test.
#[gpui_kit::test]
fn what_is_expanded_comes_back(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(id) = connect(&mut app) else {
        return;
    };
    let labels = |app: &mut TestApp| -> Vec<String> {
        app.update(|_, cx| {
            let tree = shell::tool::<ObjectTree>(cx).unwrap();
            lines(&tree.read(cx).rows)
        })
    };
    let class = ObjectRef::new(
        ObjectKind::Column,
        ObjectName::new("information_schema", "sql_sizing"),
    )
    .with_detail("sizing_id");
    app.update(|window, cx| {
        super::SYSTEM.set(true, cx);
        super::reveal(id, class.clone(), window, cx);
    });
    let expected = "          sizing_id".to_owned();
    app.wait(|_, cx| {
        let tree = shell::tool::<ObjectTree>(cx).unwrap();
        lines(&tree.read(cx).rows).contains(&expected)
    });
    // The keyboard goes on from there: to the group, and closes it.
    app.press("left");
    app.press("left");
    assert!(!labels(&mut app).contains(&expected));
    app.press("right");
    assert!(labels(&mut app).contains(&expected));
    app.press("ctrl-c");
    let copied = app.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    // A group has no name to copy.
    assert_eq!(copied, None);
    app.press("down");
    app.press("ctrl-c");
    let copied = app.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("sizing_id"));
    // Typing looks for a name.
    app.input("s");
    app.wait(|_, cx| {
        let tree = shell::tool::<ObjectTree>(cx).unwrap();
        tree.read(cx).filter.read(cx).value() == "s"
    });
    let saved = app.store.clone();
    app.wait(|_, _| {
        let saved = saved.layouts().get("object_tree").recv_blocking();
        saved.unwrap().is_some()
    });
    let store = app.quit();

    let mut app = TestApp::start(store, &mut cx.new_app());
    app.wait(|_, cx| !cx.global::<Memory>().toggled.is_empty());
    app.update(|_, cx| {
        let connections = crate::state::State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
    });
    app.wait(|_, cx| {
        let tree = shell::tool::<ObjectTree>(cx).unwrap();
        lines(&tree.read(cx).rows).contains(&expected)
    });
}

/// Waiting for a schema that never comes must not decide where queries go.
#[gpui_kit::test]
fn showing_an_object_does_not_hold_the_active_connection(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(id) = connect(&mut app) else {
        return;
    };
    let mut other = ConnectionProfile::new(parse_url("postgres://a@localhost/b").unwrap().0);
    other.name = "Other".into();
    let other_id = other.id;
    let connections = |app: &mut TestApp| app.update(|_, cx| State::global(cx).connections.clone());
    let connections = connections(&mut app);
    let gone = ObjectRef::new(
        ObjectKind::Relation(RelationKind::Table),
        ObjectName::new("there is no such schema", "a"),
    );
    app.update(|window, cx| {
        connections.update(cx, |connections, cx| {
            connections.save(other, cx);
            connections.set_active(other_id, cx);
        });
        super::reveal(id, gone, window, cx);
    });
    app.wait(|_, cx| connections.read(cx).active() == Some(id));
    let rebuild = |app: &mut TestApp| {
        app.update(|_, cx| {
            let tree = shell::tool::<ObjectTree>(cx).unwrap();
            tree.update(cx, |tree, cx| tree.rebuild_soon(cx));
        });
    };
    rebuild(&mut app);
    app.update(|_, cx| connections.update(cx, |c, cx| c.set_active(other_id, cx)));
    for _ in 0..3 {
        rebuild(&mut app);
    }
    let (active, selected) = app.update(|_, cx| {
        let tree = shell::tool::<ObjectTree>(cx).unwrap().read(cx);
        (connections.read(cx).active(), tree.selected_node().cloned())
    });
    assert_eq!(active, Some(other_id));
    assert_eq!(selected, Some(TreeNode::Connection(other_id)));
}

#[gpui_kit::test]
fn the_schema_is_that_of_the_selection(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(id) = connect(&mut app) else {
        return;
    };
    assert_eq!(
        app.update(|_, cx| super::schema(id, cx)).as_deref(),
        Some("public")
    );
    let table = ObjectRef::new(
        ObjectKind::Relation(RelationKind::View),
        ObjectName::new("information_schema", "tables"),
    );
    app.update(|window, cx| super::reveal(id, table, window, cx));
    app.wait(|_, cx| super::schema(id, cx).as_deref() == Some("information_schema"));
    app.update(|_, cx| super::SYSTEM.set(false, cx));
}

#[gpui_kit::test]
fn a_new_connection_is_scrolled_into_view(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let last = app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            let mut last = Uuid::nil();
            for ix in 0..80 {
                let url = format!("postgres://a@localhost/db{ix}");
                let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
                last = profile.id;
                connections.save(profile, cx);
                if ix == 0 {
                    connections.set_active(last, cx);
                }
            }
            last
        })
    });
    let tree = app.update(|_, cx| shell::tool::<ObjectTree>(cx).unwrap());
    app.wait(|_, cx| tree.read(cx).rows.len() == 80);
    app.update(|_, cx| {
        tree.update(cx, |tree, cx| tree.select(0, cx));
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.set_active(last, cx));
    });
    app.wait(|_, cx| {
        let scroll = tree.read(cx).scroll.0.borrow();
        scroll.base_handle.offset().y < gpui_kit::px(-100.)
    });
}

/// The whole name is only of use if the tree cuts it off, and it must never
/// cover the menu.
#[gpui_kit::test]
fn only_long_names_have_a_tooltip(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let profile = |name: String| {
        let mut profile = ConnectionProfile::new(parse_url("postgres://a@localhost/b").unwrap().0);
        profile.name = name;
        profile
    };
    let (short, long) = (profile("Short".into()), profile("Long ".repeat(40)));
    // The rows go by their place.
    let (short_row, long_row) = (0_usize, 1_usize);
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            connections.save(short, cx);
            connections.save(long, cx);
        });
    });
    app.wait(|_, cx| {
        let tree = shell::tool::<ObjectTree>(cx).unwrap();
        lines(&tree.read(cx).rows).len() == 2
    });
    app.update(|window, _| assert_eq!(window.within("rows").find_all(long_row).len(), 1));
    let mut is_shown = |act: &dyn Fn(&mut Window, &mut App)| {
        app.update(act);
        app.pass(Duration::from_secs(2));
        app.update(|_, _| {});
        app.update(|window, _| window.try_find("whole-name").is_some())
    };
    assert!(!is_shown(&|window, cx| window
        .within("rows")
        .hover(short_row, cx)));
    assert!(is_shown(&|window, cx| window
        .within("rows")
        .hover(long_row, cx)));
    // Away from the row, and back again right before the menu opens.
    assert!(!is_shown(&|window, cx| window.hover("tree-menu", cx)));
    assert!(!is_shown(&|window, cx| {
        window.within("rows").hover(long_row, cx);
        window.within("rows").right_click(long_row, cx);
    }));
}

/// The outline of the menu of a row.
fn menu(app: &mut TestApp, node: &TreeNode) -> Vec<String> {
    app.update(|_, cx| outline(super::view::entries(node, cx)))
}

#[gpui_kit::test]
fn a_long_menu_has_lists_that_say_what_is_in_them(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(connection) = connect(&mut app) else {
        return;
    };
    let node = TreeNode::Object {
        connection,
        object: relation("orders"),
    };
    let titles = menu(&mut app, &node);
    let top = titles.iter().filter(|title| !title.starts_with(' '));
    assert_eq!(
        top.collect::<Vec<_>>(),
        [
            "Open data",
            "Design table",
            "New",
            "Show",
            "Data",
            "Maintenance",
            "Compare and back up",
            "Change",
            "Copy name",
            "Drop…"
        ],
        "{titles:#?}"
    );
    for title in ["Overview", "DDL", "Trigger", "Delete all rows…"] {
        assert!(titles.contains(&format!("  {title}")), "{titles:#?}");
    }
    // What was once “More”, “Edit”, “Edit…”.
    let titles = menu(&mut app, &TreeNode::Connection(connection));
    assert!(titles.contains(&"Edit connection…".into()), "{titles:#?}");
    assert!(titles.contains(&"  Database…".into()), "{titles:#?}");
}

#[gpui_kit::test]
fn a_group_offers_one_more_of_its_kind(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(connection) = connect(&mut app) else {
        return;
    };
    let group = |title, schema: &str, table: &str| TreeNode::Group {
        connection,
        title,
        of: ObjectName::new(schema, table),
    };
    for (node, first) in [
        (group("Databases", "", ""), "New database…"),
        (group("Roles", "", ""), "New role…"),
        (group("Tables", "public", ""), "New table"),
        (group("Functions", "public", ""), "New function"),
        (group("Triggers", "public", "orders"), "New trigger"),
        // Nothing can be made here.
        (group("Publications", "", ""), "Refresh"),
    ] {
        let titles = menu(&mut app, &node);
        assert_eq!(titles[0], first, "{titles:#?}");
        assert_eq!(titles.last().unwrap(), "Refresh");
    }
}
