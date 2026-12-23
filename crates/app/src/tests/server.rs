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
