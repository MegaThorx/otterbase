use std::time::Duration;

use gpui_kit::{
    TestAppContext, VisualTestContext, component::WindowExt as _, point, px,
    test::TestQueryExt as _,
};
use otterbase_store::Store;
use uuid::Uuid;

use super::{TestApp, connect};
use crate::{
    features::history::History,
    shell,
    state::{State, connections::ConnectionsEvent, notices},
};

/// Lets every timer in between come to its end.
fn pass(app: &mut TestApp, seconds: u32) {
    for _ in 0..seconds * 4 {
        app.pass(Duration::from_millis(250));
        app.update(|_, _| {});
    }
}

fn shown(app: &mut TestApp) -> usize {
    app.update(|window, cx| window.notifications(cx).len())
}

fn point_at(app: &mut TestApp, x: f32, y: f32) {
    let mut cx = VisualTestContext::from_window(app.window, &app.cx);
    cx.simulate_mouse_move(point(px(x), px(y)), None, Default::default());
}

#[gpui_kit::test]
fn an_error_goes_by_itself_but_can_still_be_read(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.resize(1000., 700.);
    point_at(&mut app, 100., 100.);
    app.update(|_, cx| notices::error("It broke", "Here is why.", cx));
    pass(&mut app, 12);
    assert_eq!(shown(&mut app), 1);
    // Not while somebody may be reading it, so it is still there long after.
    point_at(&mut app, 850., 90.);
    pass(&mut app, 30);
    assert_eq!(shown(&mut app), 1);
    point_at(&mut app, 100., 100.);
    pass(&mut app, 6);
    assert_eq!(shown(&mut app), 0);

    app.click_label("Recent notices");
    app.pass(Duration::from_millis(500));
    app.update(|window, cx| {
        assert!(shell::tool::<History>(cx).is_some());
        window.find_by_label("Copy");
    });
    let recent = app.update(|_, cx| {
        let notices = State::global(cx).notices.read(cx);
        notices.recent().next().unwrap().message.clone()
    });
    assert_eq!(recent, "Here is why.");
}

#[gpui_kit::test]
fn trouble_with_a_connection_ends_when_it_is_back(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(id) = connect(&mut app) else {
        return;
    };
    let connections = app.update(|_, cx| State::global(cx).connections.clone());
    app.update(|_, cx| {
        notices::trouble(id, "The connection was lost", "", cx);
        notices::trouble(Uuid::new_v4(), "Another one was lost", "", cx);
    });
    pass(&mut app, 1);
    assert_eq!(shown(&mut app), 2);
    app.update(|_, cx| connections.update(cx, |_, cx| cx.emit(ConnectionsEvent::Opened(id))));
    pass(&mut app, 1);
    assert_eq!(shown(&mut app), 1);
}
