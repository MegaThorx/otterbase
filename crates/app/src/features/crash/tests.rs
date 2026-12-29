use std::{fs, path::Path, time::Duration};

use gpui_kit::{TestAppContext, component::WindowExt as _, test::TestQueryExt as _};
use otterbase_store::Store;

use crate::tests::TestApp;

fn start(store: Store, folder: &Path, cx: &mut TestAppContext) -> TestApp {
    let folder = folder.to_owned();
    cx.update(|cx| super::look_in(Some(folder), cx));
    TestApp::start(store, cx)
}

fn shown(app: &mut TestApp) -> usize {
    app.pass(Duration::from_secs(1));
    app.update(|window, cx| window.notifications(cx).len())
}

#[gpui_kit::test]
fn a_report_is_told_once(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let report = "Otterbase closed unexpectedly.\n\nMessage: it broke\n";
    fs::write(folder.path().join("crash-0000000000002-2-0.txt"), report).unwrap();
    fs::write(folder.path().join("crash-0000000000001-1-0.txt"), "older").unwrap();

    let mut app = start(Store::in_memory(), folder.path(), cx);
    app.wait(|window, cx| !window.notifications(cx).is_empty());
    app.update(|window, _| {
        window.find_by_label("Show in folder");
        window.find_by_label("Report an issue");
    });
    app.click_label("Copy details");
    let copied = app.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some(report));
    let store = app.quit();

    // The same report says nothing the second time.
    let mut app = start(store, folder.path(), &mut cx.new_app());
    assert_eq!(shown(&mut app), 0);
    let store = app.quit();

    // A new one does.
    fs::write(folder.path().join("crash-0000000000003-3-0.txt"), "newer").unwrap();
    let mut app = start(store, folder.path(), &mut cx.new_app());
    app.wait(|window, cx| !window.notifications(cx).is_empty());
    app.click_label("Copy details");
    let copied = app.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("newer\n"));
}

#[gpui_kit::test]
fn without_a_report_nothing_is_said(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut app = start(Store::in_memory(), &folder.path().join("crashes"), cx);
    assert_eq!(shown(&mut app), 0);
    // The command works without one, and makes the folder.
    app.update(|window, cx| crate::registry::commands::run("crash.show", window, cx));
    app.wait(|_, _| folder.path().join("crashes").is_dir());
}
