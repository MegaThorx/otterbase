//! Tests of the whole app in a window without a screen. Tests of one feature
//! belong into its own module and can use [`TestApp`] as well.

mod connections;
mod notices;
mod restart;
mod server;
mod shell;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    component::{Root, WindowExt as _},
    test::{TestQueryExt as _, TestWindowExt as _},
    *,
};
use otterbase_core::{ConnectionProfile, Core, parse_url};
use otterbase_store::{MemorySecrets, Secrets, Store, Vault};

use crate::{shell as window_shell, shell::Workspace, state::State};

/// Opens a connection to the test server and waits until its schemas are
/// known. `None` without OTTERBASE_TEST_URL.
pub fn connect(app: &mut TestApp) -> Option<uuid::Uuid> {
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        eprintln!("skipped: OTTERBASE_TEST_URL is not set");
        return None;
    };
    Some(connect_to(
        app,
        ConnectionProfile::new(parse_url(&url).unwrap().0),
    ))
}

pub fn connect_to(app: &mut TestApp, profile: ConnectionProfile) -> uuid::Uuid {
    let id = profile.id;
    let (connections, catalogs) = app.update(|_, cx| {
        let state = State::global(cx);
        (state.connections.clone(), state.catalogs.clone())
    });
    app.update(|_, cx| {
        connections.update(cx, |connections, cx| {
            connections.save(profile, cx);
            drop(connections.open(id, cx));
        });
    });
    app.wait(|_, cx| {
        let catalog = catalogs.read(cx).catalog(id);
        catalog.is_some_and(|catalog| !catalog.schemas.is_empty())
    });
    id
}

/// The app with a store that is only kept in memory.
pub struct TestApp {
    pub store: Store,
    window: AnyWindowHandle,
    cx: TestAppContext,
}

impl TestApp {
    /// Starts the app. Pass on the store of an earlier one to restart it.
    pub fn start(store: Store, cx: &mut TestAppContext) -> Self {
        // Never the keychain of whoever runs the tests.
        Self::start_with(store, Arc::new(MemorySecrets::default()), cx)
    }

    pub fn start_with(store: Store, keychain: Arc<dyn Secrets>, cx: &mut TestAppContext) -> Self {
        cx.executor().allow_parking();
        let opened = store.flush();
        cx.update(|cx| {
            gpui_kit::init(cx);
            let core = Core::new().expect("network threads");
            crate::init(core, store.clone(), Vault::new(keychain), cx);
        });
        let window = cx.add_window(|window, cx| {
            let workspace = cx.new(|cx| Workspace::new(window, cx));
            window_shell::start(opened, window, cx);
            Root::new(workspace, window, cx)
        });
        let mut app = Self {
            store,
            window: window.into(),
            cx: cx.clone(),
        };
        app.wait(|_, cx| window_shell::documents(cx).read(cx).is_ready());
        app
    }

    pub fn update<T>(&mut self, act: impl FnOnce(&mut Window, &mut App) -> T) -> T {
        let result = self.cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            act(window, cx)
        });
        self.cx.run_until_parked();
        result.expect("the window is open")
    }

    /// Ctrl stands for Cmd on macOS, but where the system needs that itself.
    pub fn press(&mut self, keys: &str) {
        const SAME: [&str; 7] = [
            "ctrl-f2",
            "ctrl-space",
            "ctrl-`",
            "ctrl-tab",
            "ctrl-pageup",
            "ctrl-pagedown",
            "ctrl-alt-pagedown",
        ];
        let keys = match cfg!(target_os = "macos") && !SAME.contains(&keys) {
            true => keys.replace("ctrl-", "cmd-"),
            false => keys.to_owned(),
        };
        self.press_exactly(&keys);
    }

    /// For what isn't a shortcut of the app, and so is the same everywhere.
    pub fn press_exactly(&mut self, keys: &str) {
        self.update(|window, cx| window.press(keys, cx));
    }

    pub fn resize(&mut self, width: f32, height: f32) {
        let size = size(px(width), px(height));
        self.cx.simulate_window_resize(self.window, size);
        self.cx.run_until_parked();
    }

    /// Clicks in the middle of what has this label.
    #[track_caller]
    pub fn click_label(&mut self, label: &str) {
        let at = self.update(|window, _| window.find_by_label(label).bounds().center());
        self.click_at(at);
    }

    /// For a label that is also somewhere else.
    pub fn click_label_in(&mut self, scope: &'static str, label: &str) {
        let at = self.update(|window, _| {
            let found = window.within(scope).find_by_label(label);
            found.bounds().center()
        });
        self.click_at(at);
    }

    pub fn click_at(&mut self, at: gpui_kit::Point<gpui_kit::Pixels>) {
        let (window, button) = (self.window, gpui_kit::MouseButton::Left);
        let mut cx = gpui_kit::VisualTestContext::from_window(window, &self.cx);
        cx.simulate_mouse_move(at, None, Default::default());
        cx.simulate_mouse_down(at, button, Default::default());
        cx.simulate_mouse_up(at, button, Default::default());
        self.pass(Duration::from_millis(50));
    }

    pub fn input(&mut self, text: &str) {
        self.update(|window, cx| window.input(text, cx));
    }

    /// Lets the timers of the app go on.
    pub fn pass(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
    }

    /// Waits for work on other threads. That long only on a very busy computer.
    #[track_caller]
    pub fn wait(&mut self, done: impl FnMut(&mut Window, &mut App) -> bool) {
        self.wait_or(done, |_, _| String::new());
    }

    /// The same, but says what is there instead if it takes too long.
    #[track_caller]
    pub fn wait_or(
        &mut self,
        mut done: impl FnMut(&mut Window, &mut App) -> bool,
        instead: impl FnOnce(&mut Window, &mut App) -> String,
    ) {
        let started = Instant::now();
        let mut tries = 0;
        // Drawing long texts can take seconds, so some tries are always made.
        while started.elapsed() < Duration::from_secs(20) || tries < 40 {
            if self.update(&mut done) {
                return;
            }
            tries += 1;
            std::thread::sleep(Duration::from_millis(5));
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
        let (instead, notices) =
            self.update(|window, cx| (instead(window, cx), window.notifications(cx).len()));
        let time = started.elapsed().as_secs();
        panic!("this took too long. {instead} ({notices} notices, {tries} tries in {time} s)");
    }

    /// Closes the window, which quits the app.
    pub fn quit(mut self) -> Store {
        self.update(|window, _| window.remove_window());
        self.cx.quit();
        self.store.clone()
    }
}

/// Work that waits for the store must hear from it while there is an app.
impl Drop for TestApp {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = self.store.flush().recv_blocking();
            self.cx.run_until_parked();
        }
    }
}
