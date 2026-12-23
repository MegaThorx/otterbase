use gpui_kit::TestAppContext;
use otterbase_core::{ConnectionProfile, catalog::ObjectName, parse_url};
use otterbase_store::{HistoryFilter, Store};

use super::TestApp;
use crate::{
    features::query::{self, QueryEditor},
    shell,
    state::{State, connections::ConnectionState},
};

/// Browsing, running, and disconnecting on a real server. Without
/// OTTERBASE_TEST_URL there is nothing to test.
#[gpui_kit::test]
fn from_connecting_to_disconnecting(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        eprintln!("skipped: OTTERBASE_TEST_URL is not set");
        return;
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    let id = profile.id;
    let (connections, catalogs) = app.update(|_, cx| {
        let state = State::global(cx);
        (state.connections.clone(), state.catalogs.clone())
    });
    app.update(|_, cx| connections.update(cx, |connections, cx| connections.save(profile, cx)));

    // Running connects first.
    let sql = "select n, 'x' from generate_series(1, 30000) n";
    app.update(|window, cx| {
        let editor = query::open(sql, Some(id), window, cx);
        editor.update(cx, QueryEditor::run);
    });
    let editor = app
        .update(|_, cx| shell::active::<QueryEditor>(cx))
        .unwrap();
    let rows = editor.clone();
    let rows = move |cx: &gpui_kit::App| {
        let results = rows.read(cx).results.read(cx);
        results.table.read(cx).delegate().rows()
    };
    app.wait(|_, cx| rows(cx) == 10_000);
    app.update(|_, cx| {
        assert_eq!(connections.read(cx).state(id), ConnectionState::Open);
        assert!(editor.read(cx).is_running(cx));
    });

    app.wait(|_, cx| {
        catalogs
            .read(cx)
            .catalog(id)
            .is_some_and(|c| !c.schemas.is_empty())
    });
    let name = ObjectName::new("information_schema", "tables");
    app.update(|_, cx| {
        let known = catalogs.read(cx).catalog(id).unwrap();
        assert!(!known.schema("information_schema").unwrap().loaded);
        catalogs.update(cx, |catalogs, cx| {
            catalogs.want_schema(id, "information_schema", cx);
            assert!(catalogs.is_reading_schema(id, "information_schema"));
        });
    });
    app.wait(|_, cx| {
        let catalog = catalogs.read(cx).catalog(id).unwrap();
        catalog.relation(&name).is_some()
    });

    app.press("ctrl-f2");
    app.wait(|_, cx| !editor.read(cx).is_running(cx));
    assert_eq!(app.update(|_, cx| rows(cx)), 10_000);

    app.update(|_, cx| connections.update(cx, |connections, cx| connections.close(id, cx)));
    app.update(|_, cx| {
        assert!(!editor.read(cx).is_connected());
        assert!(catalogs.read(cx).catalog(id).is_none());
    });

    let history = || HistoryFilter {
        connection_id: Some(id),
        ..HistoryFilter::default()
    };
    let store = app.store.clone();
    app.wait(|_, _| {
        let entries = store.history().list(history()).recv_blocking().unwrap();
        // Only what the user ran, not what the tree asked for.
        !entries.is_empty() && entries.iter().all(|entry| entry.sql == sql)
    });
}

#[gpui_kit::test]
fn usages_lead_to_open_tabs(cx: &mut TestAppContext) {
    use otterbase_core::catalog::{ObjectKind, ObjectName, ObjectRef, RelationKind};

    use crate::features::{
        object::{self, Page},
        object_tree,
        query::QueryEditor,
        usages::Usages,
    };

    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(id) = super::connect(&mut app) else {
        return;
    };
    let table = ObjectRef::new(
        ObjectKind::Relation(RelationKind::View),
        ObjectName::new("information_schema", "applicable_roles"),
    );
    app.update(|window, cx| {
        let sql = "-- applicable_roles\nselect 1;\nselect * from applicable_roles";
        crate::features::query::open(sql, Some(id), window, cx);
    });
    app.update(|window, cx| drop(object::open(id, table.clone(), Page::Ddl, window, cx)));
    assert!(app.update(|_, cx| crate::shell::active::<QueryEditor>(cx).is_none()));
    app.press("alt-f7");
    // Another view depends on it.
    app.wait(|_, cx| {
        let tool = crate::shell::tool::<Usages>(cx);
        tool.is_some_and(|tool| {
            tool.read(cx)
                .found()
                .iter()
                .any(|name| name == "administrable_role_authorizations")
        })
    });
    // The last one is in the tab, on the line that isn't a comment.
    for _ in 0..200 {
        app.press("down");
    }
    app.press("enter");
    app.wait(|_, cx| crate::shell::active::<QueryEditor>(cx).is_some());
    let line = app.update(|_, cx| {
        let editor = crate::shell::active::<QueryEditor>(cx).unwrap();
        editor.read(cx).editor.read(cx).cursor_position().line
    });
    assert_eq!(line, 2);
    // Opening the same object again shows the tab that is there.
    let before = app.update(|_, cx| crate::shell::contents(cx).len());
    app.update(|window, cx| drop(object::open(id, table.clone(), Page::Overview, window, cx)));
    assert_eq!(app.update(|_, cx| crate::shell::contents(cx).len()), before);
    app.update(|window, cx| object_tree::reveal(id, table, window, cx));
}
