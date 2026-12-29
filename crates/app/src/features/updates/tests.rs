use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use gpui_kit::{App, TestAppContext, component::WindowExt as _, test::TestQueryExt as _};
use otterbase_store::Store;
use serde_json::json;

use super::{CHECKED_AT, DISMISSED, FOUND, ON, Source, now};
use crate::{registry::commands, state::State, tests::TestApp};

/// Stands in for GitHub, and counts how often it is asked.
fn github(answer: Result<&'static str, &'static str>, cx: &mut TestAppContext) -> Arc<AtomicUsize> {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let source = Source(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        answer.map(str::to_owned).map_err(str::to_owned)
    }));
    cx.update(|cx| cx.set_global(source));
    asked
}

/// A store of somebody who switched it on.
fn wanted() -> Store {
    let store = Store::in_memory();
    let saved = store.settings().set(ON.key, &json!(true));
    saved.recv_blocking().unwrap();
    store
}

fn is_shown(app: &mut TestApp, label: &str) -> bool {
    app.update(|window, _| window.try_find_by_label(label).is_some())
}

fn notices(app: &mut TestApp) -> usize {
    app.update(|window, cx| window.notifications(cx).len())
}

/// The title of the latest notice.
fn told(cx: &App) -> Option<String> {
    let notices = State::global(cx).notices.read(cx);
    notices
        .recent()
        .next()
        .map(|notice| notice.title.to_string())
}

const NEWER: &str = r#"[{"tag_name": "v999.0.0"}, {"tag_name": "v0.0.1"}]"#;
const NEWEST: &str = r#"[{"tag_name": "v999.0.1"}, {"tag_name": "v999.0.0"}]"#;
const OUT: &str = "Otterbase 999.0.0 is out";

#[gpui_kit::test]
fn nobody_is_asked_unless_the_user_wants_it(cx: &mut TestAppContext) {
    let asked = github(Ok(NEWER), cx);
    let mut app = TestApp::start(Store::in_memory(), cx);
    // Not later either, as long as it is open.
    for _ in 0..30 {
        app.pass(std::time::Duration::from_secs(60 * 60));
        app.update(|_, _| {});
    }
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert!(!is_shown(&mut app, OUT));
    assert_eq!(app.update(|_, cx| CHECKED_AT.get(cx)), None);

    // Switching it on asks at once, and only once.
    app.update(|_, cx| ON.set(true, cx));
    app.wait(|window, _| window.try_find_by_label(OUT).is_some());
    app.update(|_, cx| ON.set(false, cx));
    app.update(|_, cx| ON.set(true, cx));
    app.pass(std::time::Duration::from_secs(2 * 60 * 60));
    app.update(|_, _| {});
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // It tells without getting in the way.
    assert_eq!(notices(&mut app), 0);
}

#[gpui_kit::test]
fn a_newer_version_is_shown_and_can_be_hidden(cx: &mut TestAppContext) {
    let asked = github(Ok(NEWER), cx);
    let mut app = TestApp::start(wanted(), cx);
    app.wait(|window, _| window.try_find_by_label(OUT).is_some());
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(app.update(|_, cx| CHECKED_AT.get(cx)).is_some());
    app.click_label("Hide this version");
    assert!(!is_shown(&mut app, OUT));
    let store = app.quit();

    // It stays hidden, and nobody is asked twice a day.
    let mut cx = cx.new_app();
    let asked = github(Ok(NEWER), &mut cx);
    let mut app = TestApp::start(store, &mut cx);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert!(!is_shown(&mut app, OUT));
    // A day later it is still the same one.
    app.update(|_, cx| CHECKED_AT.set(Some(now() - 24 * 60 * 60), cx));
    app.wait(|_, _| asked.load(Ordering::SeqCst) == 1);
    app.pass(std::time::Duration::from_millis(100));
    assert!(!is_shown(&mut app, OUT));
    let store = app.quit();

    // Until there is an even newer one.
    let mut cx = cx.new_app();
    github(Ok(NEWEST), &mut cx);
    let mut app = TestApp::start(store, &mut cx);
    assert!(!is_shown(&mut app, "Otterbase 999.0.1 is out"));
    app.update(|_, cx| CHECKED_AT.set(Some(0), cx));
    app.wait(|window, _| {
        let found = window.try_find_by_label("Otterbase 999.0.1 is out");
        found.is_some()
    });
}

#[gpui_kit::test]
fn what_was_found_is_still_shown_the_next_time(cx: &mut TestAppContext) {
    github(Ok(NEWER), cx);
    let mut app = TestApp::start(wanted(), cx);
    app.wait(|window, _| window.try_find_by_label(OUT).is_some());
    let store = app.quit();
    let mut cx = cx.new_app();
    let asked = github(Err("No network."), &mut cx);
    let mut app = TestApp::start(store, &mut cx);
    assert!(is_shown(&mut app, OUT));
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[gpui_kit::test]
fn a_failure_says_nothing_and_waits_for_the_next_day(cx: &mut TestAppContext) {
    let asked = github(Err("No network."), cx);
    let mut app = TestApp::start(wanted(), cx);
    app.wait(|_, _| asked.load(Ordering::SeqCst) == 1);
    app.pass(std::time::Duration::from_secs(3 * 60 * 60));
    app.update(|_, cx| ON.set(false, cx));
    app.update(|_, cx| ON.set(true, cx));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(notices(&mut app), 0);
    assert_eq!(app.update(|_, cx| FOUND.get(cx)), None);
    let store = app.quit();

    // Nor does a restart on the same day ask again.
    let mut cx = cx.new_app();
    let asked = github(Ok("<html>Not today</html>"), &mut cx);
    let mut app = TestApp::start(store, &mut cx);
    app.pass(std::time::Duration::from_millis(100));
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    // An answer that makes no sense is a failure too.
    app.update(|_, cx| CHECKED_AT.set(None, cx));
    app.wait(|_, _| asked.load(Ordering::SeqCst) == 1);
    app.pass(std::time::Duration::from_millis(100));
    assert_eq!(notices(&mut app), 0);
}

#[gpui_kit::test]
fn the_command_always_answers(cx: &mut TestAppContext) {
    // Even if the setting is off.
    let asked = github(Ok(NEWER), cx);
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(|_, cx| DISMISSED.set(Some("999.0.0".into()), cx));
    app.update(|window, cx| commands::run("updates.check", window, cx));
    app.wait(|_, cx| told(cx).as_deref() == Some(OUT));
    assert_eq!(notices(&mut app), 1);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // The user asked, so what was hidden is back.
    assert!(is_shown(&mut app, OUT));
    assert!(!app.update(|_, cx| ON.get(cx)));
    app.quit();

    let mut cx = cx.new_app();
    github(Ok(r#"[{"tag_name": "v0.0.1"}]"#), &mut cx);
    let mut app = TestApp::start(Store::in_memory(), &mut cx);
    app.update(|window, cx| commands::run("updates.check", window, cx));
    app.wait(|_, cx| told(cx).as_deref() == Some("You have the newest version"));
    app.quit();

    let mut cx = cx.new_app();
    github(Err("No network."), &mut cx);
    let mut app = TestApp::start(Store::in_memory(), &mut cx);
    app.update(|window, cx| commands::run("updates.check", window, cx));
    app.wait(|_, cx| told(cx).as_deref() == Some("Updates can't be checked"));
    assert_eq!(notices(&mut app), 1);
}
