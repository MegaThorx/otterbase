use std::time::Duration;

use gpui_kit::TestAppContext;
use otterbase_store::{Store, StoredDocument};
use serde_json::json;
use uuid::Uuid;

use super::TestApp;
use crate::{features::query::QueryEditor, shell};

fn text(app: &mut TestApp) -> Option<String> {
    app.update(|_, cx| {
        let editor = shell::active::<QueryEditor>(cx)?;
        Some(editor.read(cx).editor.read(cx).value().to_string())
    })
}

#[gpui_kit::test]
fn tabs_come_back(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.press("ctrl-t");
    app.input("first");
    app.press("ctrl-t");
    // Quitting saves what was typed at the last moment.
    app.input("second 🦦");
    let store = app.quit();
    assert_eq!(store.documents().list().recv_blocking().unwrap().len(), 2);

    let mut app = TestApp::start(store, &mut cx.new_app());
    assert_eq!(text(&mut app).as_deref(), Some("second 🦦"));
    app.press("ctrl-w");
    assert_eq!(text(&mut app).as_deref(), Some("first"));
    // New tabs go on counting.
    app.press("ctrl-t");
    let saved = app.store.clone();
    app.wait(|_, _| {
        let saved = saved.documents().list().recv_blocking().unwrap();
        saved.iter().any(|document| document.state["number"] == 3)
    });
}

#[gpui_kit::test]
fn typing_without_a_pause_is_saved(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.press("ctrl-t");
    let store = app.store.clone();
    let is_saved = || {
        let saved = store.documents().list().recv_blocking().unwrap();
        saved.iter().any(|document| document.text.contains("xxx"))
    };
    for _ in 0..60 {
        app.input("x");
        app.pass(Duration::from_millis(50));
    }
    // Neither closed nor paused, as if it had crashed.
    assert!(is_saved());
}

#[gpui_kit::test]
fn nothing_typed_is_lost_when_the_rest_is_broken(cx: &mut TestAppContext) {
    let store = Store::in_memory();
    let document = |kind: &str, text: &str| StoredDocument {
        id: Uuid::new_v4(),
        kind: kind.into(),
        connection_id: Some(Uuid::new_v4()),
        state: json!([1]),
        text: text.into(),
    };
    let query = document("query", "select 1");
    let future = document("from-the-future", "keep me");
    drop(store.documents().save(query));
    drop(store.documents().save(future.clone()));
    drop(store.layouts().set("main", json!({ "center": 3 })));

    let mut app = TestApp::start(store, cx);
    assert!(!app.update(|_, cx| shell::documents(cx).read(cx).is_empty()));
    let store = app.quit();
    let saved = store.documents().list().recv_blocking().unwrap();
    assert_eq!(saved.len(), 2);
    assert!(saved.contains(&future));
}
