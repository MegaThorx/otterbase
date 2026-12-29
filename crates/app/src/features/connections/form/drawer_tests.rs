use gpui_kit::{TestAppContext, component::WindowExt as _, point, px, test::TestWindowExt as _};
use otterbase_core::{ConnectionParams, ConnectionProfile, TlsMode};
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

/// The form for a new connection, filled from a URL.
fn pasted(url: &str, cx: &mut TestAppContext) -> TestApp {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(super::add);
    assert!(is_open(&mut app));
    paste(&mut app, url);
    app
}

/// Another URL in place of the one that is there.
fn paste(app: &mut TestApp, url: &str) {
    app.press("ctrl-a");
    app.input(url);
    app.pass(std::time::Duration::from_millis(100));
}

fn has_hint(app: &mut TestApp) -> bool {
    app.update(|window, _| window.try_find("encryption-hint").is_some())
}

#[gpui_kit::test]
fn an_open_way_to_a_far_host_gets_a_hint(cx: &mut TestAppContext) {
    let mut app = pasted("postgres://me@db.example.com/shop", cx);
    assert!(has_hint(&mut app));
    // Also where the modes are explained.
    app.update(|window, cx| window.click(("segment", 1usize), cx));
    assert!(has_hint(&mut app));
}

#[gpui_kit::test]
fn the_hint_follows_the_mode_of_a_url(cx: &mut TestAppContext) {
    let mut app = pasted("postgres://me@db.example.com/shop?sslmode=require", cx);
    assert!(has_hint(&mut app));
    paste(
        &mut app,
        "postgres://me@db.example.com/shop?sslmode=verify-full",
    );
    assert!(!has_hint(&mut app));
    paste(&mut app, "mysql://me@db.example.com/shop?ssl-mode=DISABLED");
    assert!(has_hint(&mut app));
}

#[gpui_kit::test]
fn a_host_nearby_gets_no_hint(cx: &mut TestAppContext) {
    let mut app = pasted("postgres://me@localhost/shop?sslmode=disable", cx);
    assert!(!has_hint(&mut app));
    paste(&mut app, "postgres://me@192.168.1.20/shop");
    assert!(!has_hint(&mut app));
    paste(&mut app, "postgres://me@8.8.8.8/shop");
    assert!(has_hint(&mut app));
    paste(&mut app, "sqlite:///data/shop.db");
    assert!(!has_hint(&mut app));
}

#[gpui_kit::test]
fn an_ssh_tunnel_needs_no_hint(cx: &mut TestAppContext) {
    let mut app = pasted("postgres://me@db.example.com/shop", cx);
    app.update(|window, cx| window.click("use-ssh", cx));
    assert!(!has_hint(&mut app));
    app.update(|window, cx| window.click("use-ssh", cx));
    assert!(has_hint(&mut app));
}

#[gpui_kit::test]
fn the_hint_switches_to_verification(cx: &mut TestAppContext) {
    let mut app = pasted("postgres://me@db.example.com/shop", cx);
    app.update(|window, cx| window.click("verify-server", cx));
    assert!(!has_hint(&mut app));
    app.update(|window, cx| window.click("save", cx));
    assert!(!is_open(&mut app));
    let mode = app.update(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        let saved = connections.profiles().next().unwrap();
        saved.params.tls.mode
    });
    assert_eq!(mode, TlsMode::VerifyFull);
}
