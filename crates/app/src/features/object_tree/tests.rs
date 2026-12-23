use std::sync::Arc;

use gpui_kit::TestAppContext;
use otterbase_core::catalog::*;
use otterbase_store::Store;
use uuid::Uuid;

use super::{
    ObjectTree, memory,
    memory::Memory,
    rows::{self, Row, Source, View, Want},
};
use crate::{
    registry::TreeNode,
    shell,
    state::connections::ConnectionState,
    tests::{TestApp, connect},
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
        state: ConnectionState::Open,
        catalog: Some(Arc::new(catalog())),
        is_reading_schema: Box::new(|_| false),
        is_reading_server: false,
        databases: Vec::new(),
    }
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
    assert_eq!(lines(&rows::build(&[source()], &view).rows), ["mine"]);
    show(&mut view, &relation("Customers"));
    let built = rows::build(&[source()], &view);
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
    let built = rows::build(&[source()], &view);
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
        let built = rows::build(&[source()], &view);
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
        lines(&rows::build(&[source()], &view).rows)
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
        let rows = rows::build(&[source()], view).rows;
        rows.iter().any(|row| row.label == "pg_catalog")
    };
    assert!(!has_system(&view));
    view.system = true;
    assert!(has_system(&view));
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
