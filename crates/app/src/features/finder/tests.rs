use gpui_kit::TestAppContext;
use otterbase_store::Store;

use super::{Names, commands, current};
use crate::{
    features::object::ObjectTab,
    registry::Document as _,
    shell,
    state::State,
    tests::{TestApp, connect},
};

#[gpui_kit::test]
fn a_command_runs_and_comes_first_the_next_time(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.press("ctrl-shift-p");
    app.input("settin");
    app.press("enter");
    app.wait(|_, cx| current(cx).is_none());
    assert!(!app.update(|_, cx| shell::documents(cx).read(cx).is_empty()));

    app.press("ctrl-shift-p");
    let first = app.update(|_, cx| {
        let finder = current(cx).unwrap();
        let first = finder.read(cx).shown.first().cloned().unwrap();
        (first.heading, first.title)
    });
    assert_eq!(first, ("Recent", "Settings".into()));
    app.press("escape");
    app.wait(|_, cx| current(cx).is_none());

    // It is remembered over a restart.
    let store = app.quit();
    let mut app = TestApp::start(store, &mut cx.new_app());
    app.wait(|_, cx| {
        let entries = commands::all(None, cx);
        entries
            .first()
            .is_some_and(|entry| entry.heading == "Recent")
    });
}

/// Without OTTERBASE_TEST_URL there is nothing to test.
#[gpui_kit::test]
fn an_object_opens_even_if_enter_comes_early(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    if connect(&mut app).is_none() {
        return;
    }
    app.press("ctrl-p");
    // The names have to be there, but not the result. Even an empty server has
    // more than ten roles.
    let names = app.update(|_, cx| Names::global(cx));
    app.wait(|_, cx| names.read(cx).len() > 10 && !names.read(cx).is_reading(cx));
    app.input("pg_monitor");
    app.press("enter");
    app.wait(|_, cx| shell::active::<ObjectTab>(cx).is_some());
    let title = app.update(|_, cx| {
        let tab = shell::active::<ObjectTab>(cx).unwrap();
        tab.read(cx).title(cx)
    });
    assert_eq!(title, "pg_monitor");

    // Tab goes on to tables only, and nothing behind the popup gets the keys.
    app.press("ctrl-p");
    app.press("tab");
    app.input("pg_monitor");
    app.wait(|_, cx| current(cx).unwrap().read(cx).searching.is_none());
    assert!(app.update(|_, cx| current(cx).unwrap().read(cx).hits.is_empty()));
    app.press("shift-tab");
    app.press("ctrl-enter");
    app.wait(|_, cx| {
        let node = crate::features::object_tree::selected(cx);
        matches!(node, Some(crate::registry::TreeNode::Object { object, .. })
            if object.name.name == "pg_monitor")
    });
    app.press("ctrl-p");
    app.input("x");
    app.press("escape");
    app.wait(|_, cx| current(cx).is_none());
}

#[gpui_kit::test]
fn the_connection_in_front_comes_first(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(one) = connect(&mut app) else {
        return;
    };
    let two = connect(&mut app).unwrap();
    for id in [one, two] {
        app.update(|_, cx| {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| connections.set_active(id, cx));
        });
        app.press("ctrl-p");
        let names = app.update(|_, cx| Names::global(cx));
        app.wait(|_, cx| names.read(cx).len() > 20 && !names.read(cx).is_reading(cx));
        app.input("pg_monitor");
        app.wait(|_, cx| {
            let finder = current(cx).unwrap().read(cx);
            finder.searching.is_none() && finder.hits.len() > 1
        });
        let first = app.update(|_, cx| current(cx).unwrap().read(cx).hits[0].connection);
        assert_eq!(first, id);
        app.press("escape");
        app.wait(|_, cx| current(cx).is_none());
    }
}

#[gpui_kit::test]
fn a_command_comes_before_objects_that_fit_worse(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(id) = connect(&mut app) else {
        return;
    };
    // An editor asks for these, with functions such as make_interval.
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.set_active(id, cx));
        let catalogs = State::global(cx).catalogs.clone();
        catalogs.update(cx, |catalogs, cx| {
            catalogs.want_schema(id, "pg_catalog", cx)
        });
    });
    app.press("ctrl-p");
    app.input("mainte");
    app.wait(|_, cx| {
        let finder = current(cx).unwrap().read(cx);
        finder.searching.is_none() && !finder.hits.is_empty()
    });
    app.update(|_, cx| {
        let finder = current(cx).unwrap().read(cx);
        assert_eq!(finder.found(0, cx).title, "Maintenance");
        // All are there once.
        let titles = (0..finder.count()).map(|ix| finder.found(ix, cx).title);
        assert!(titles.into_iter().any(|title| title == "make_interval"));
    });
    app.press("escape");
    app.wait(|_, cx| current(cx).is_none());

    app.press("ctrl-p");
    app.input("pg_monitor");
    app.wait(|_, cx| {
        let finder = current(cx).unwrap().read(cx);
        finder.searching.is_none() && !finder.hits.is_empty()
    });
    app.update(|_, cx| {
        let finder = current(cx).unwrap().read(cx);
        assert_eq!(finder.found(0, cx).title, "pg_monitor");
    });
}
