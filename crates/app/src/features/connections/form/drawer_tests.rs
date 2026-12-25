use gpui_kit::{TestAppContext, component::WindowExt as _, point, px, test::TestWindowExt as _};
use otterbase_core::{ConnectionParams, ConnectionProfile};
use otterbase_store::Store;

use crate::{state::State, tests::TestApp};

fn is_open(app: &mut TestApp) -> bool {
    app.pass(std::time::Duration::from_millis(400));
    app.update(|window, cx| window.has_active_dialog(cx))
}

/// Much is typed there, so only Escape and the buttons end it.
#[gpui_kit::test]
fn stays_open_on_a_stray_click(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(super::add);
    assert!(is_open(&mut app));
    app.click_at(point(px(20.), px(300.)));
    assert!(is_open(&mut app));
    app.press("escape");
    assert!(!is_open(&mut app));
}

#[gpui_kit::test]
fn a_url_can_be_pasted_later(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let mut profile = ConnectionProfile::new(ConnectionParams {
        driver: "postgres".into(),
        host: "one.example.com".into(),
        port: 5432,
        ..ConnectionParams::default()
    });
    profile.name = "Shop".into();
    let id = profile.id;
    app.update(|window, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            connections.save(profile, cx);
        });
        super::edit(id, window, cx);
    });
    assert!(is_open(&mut app));
    app.update(|window, cx| window.click("paste-url", cx));
    app.input("postgres://me@two.example.com:5433/shop");
    app.pass(std::time::Duration::from_millis(100));
    app.update(|window, cx| window.click("save", cx));
    assert!(!is_open(&mut app));
    let params = app.update(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        connections.profile(id).unwrap().params.clone()
    });
    assert_eq!(params.host, "two.example.com");
    assert_eq!(params.port, 5433);
}
