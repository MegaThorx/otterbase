use std::{cell::Cell, rc::Rc, time::Duration};

use gpui_kit::{
    Role, TestAppContext,
    base::{self, ScrollbarMode},
    component::{ActiveTheme as _, Theme, ThemeMode, WindowExt as _},
    px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use otterbase_core::{ConnectionProfile, parse_url};
use otterbase_store::Store;
use serde_json::json;
use uuid::Uuid;

use super::TestApp;
use crate::{
    features::query::{self, PAGE_ROWS, QueryEditor},
    registry::{Document as _, Registry, Saved, commands},
    shell,
    state::{State, jobs, settings},
    ui,
};

#[gpui_kit::test]
fn shortcuts_open_and_close_tabs(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.press("ctrl-t");
    app.input("select 1");
    let editor = app
        .update(|_, cx| shell::active::<QueryEditor>(cx))
        .unwrap();
    let text = app.update(|_, cx| editor.read(cx).editor.read(cx).value().to_string());
    assert_eq!(text, "select 1");
    // The text is saved without anyone asking for it.
    let store = app.store.clone();
    app.wait(|_, _| {
        let saved = store.documents().list().recv_blocking().unwrap();
        saved.iter().any(|document| document.text == "select 1")
    });
    app.press("ctrl-w");
    assert!(app.update(|_, cx| shell::documents(cx).read(cx).is_empty()));
    assert!(store.documents().list().recv_blocking().unwrap().is_empty());
}

#[gpui_kit::test]
fn disabled_commands_do_nothing(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(|window, cx| {
        for command in [
            "query.run",
            "query.cancel",
            "tab.close",
            "catalog.refresh",
            "none",
        ] {
            commands::run(command, window, cx);
        }
    });
    app.press("ctrl-enter");
}

#[gpui_kit::test]
fn settings_are_saved_and_take_effect(cx: &mut TestAppContext) {
    let store = Store::in_memory();
    drop(store.settings().set("appearance.theme", &json!("dark")));
    drop(store.settings().set("query.page_rows", &json!("nonsense")));
    let mut app = TestApp::start(store.clone(), cx);
    assert_eq!(app.update(|_, cx| cx.theme().mode), ThemeMode::Dark);
    assert_eq!(app.update(|_, cx| PAGE_ROWS.get(cx)), 10_000);
    app.update(|_, cx| PAGE_ROWS.set(500, cx));
    assert_eq!(app.update(|_, cx| PAGE_ROWS.get(cx)), 500);
    let saved = store.settings().all().recv_blocking().unwrap();
    assert_eq!(saved["query.page_rows"], 500);
    // The default isn't kept, so that a later version can change it.
    app.update(|_, cx| PAGE_ROWS.set(10_000, cx));
    let saved = store.settings().all().recv_blocking().unwrap();
    assert!(!saved.contains_key("query.page_rows"));
}

#[gpui_kit::test]
fn jobs_report_and_can_be_stopped(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let id = app.update(|_, cx| {
        jobs::start("Waiting", cx, async |job, cx| {
            job.report(Some(0.5), "halfway", cx);
            std::future::pending::<Result<(), String>>().await
        })
    });
    let jobs = app.update(|_, cx| State::global(cx).jobs.clone());
    app.update(|_, cx| {
        let running = jobs.read(cx).running();
        assert_eq!(running[0].detail, "halfway");
        assert_eq!(running[0].progress, Some(0.5));
    });
    // Quitting only asks about those that say so.
    assert!(app.update(|_, cx| crate::shell::unkept(cx).is_empty()));
    app.update(|_, cx| jobs::ask_before_quitting(id, cx));
    let asked = app.update(|_, cx| crate::shell::unkept(cx));
    assert_eq!(asked, ["“Waiting” is still running. It will be stopped."]);
    app.update(|_, cx| jobs.update(cx, |jobs, cx| jobs.cancel(id, cx)));
    assert!(app.update(|_, cx| crate::shell::unkept(cx).is_empty()));
    assert!(app.update(|_, cx| jobs.read(cx).running().is_empty()));
    app.update(|_, cx| jobs::start("Failing", cx, async |_, _| Err::<(), _>("no")));
    assert!(app.update(|_, cx| jobs.read(cx).running().is_empty()));
}

#[gpui_kit::test]
fn a_tab_never_changes_its_connection_by_itself(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let gone = Uuid::new_v4();
    let (params, _) = parse_url("postgres://user@127.0.0.1:1/db").unwrap();
    let other = ConnectionProfile::new(params);
    app.update(|window, cx| {
        let connections = State::global(cx).connections.clone();
        let id = other.id;
        connections.update(cx, |connections, cx| {
            connections.save(other, cx);
            connections.set_active(id, cx);
        });
        query::open("delete from users", Some(gone), window, cx);
    });
    app.press("ctrl-enter");
    app.update(|_, cx| {
        let editor = shell::active::<QueryEditor>(cx).unwrap();
        assert!(!editor.read(cx).is_running(cx));
        assert_eq!(editor.read(cx).connection(), Some(gone));
    });
}

#[gpui_kit::test]
fn shortcuts_can_be_changed(cx: &mut TestAppContext) {
    use crate::features::shortcuts::Shortcuts;

    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(|window, cx| commands::run("shortcuts.show", window, cx));
    let tabs = |app: &mut TestApp| app.update(|_, cx| shell::contents(cx).len());
    let record_for = |app: &mut TestApp, id: &'static str, keys: &str| {
        app.update(|_, cx| {
            let page = shell::find::<Shortcuts>(cx, |_| true).unwrap();
            page.update(cx, |page, cx| page.record(id, cx));
        });
        app.press(keys);
    };
    let record = |app: &mut TestApp, keys: &str| record_for(app, "query.new", keys);
    let keys = |app: &mut TestApp| {
        app.update(|_, cx| {
            commands::shortcut("query.new", cx).map(|keys| (keys.modifiers, keys.key))
        })
    };
    let first = keys(&mut app);
    // While recording, the keys do nothing else.
    record(&mut app, "ctrl-alt-y");
    assert_ne!(keys(&mut app), first);
    assert_eq!(tabs(&mut app), 1);
    app.press("ctrl-t");
    assert_eq!(tabs(&mut app), 1);
    app.press("ctrl-alt-y");
    assert_eq!(tabs(&mut app), 2);

    // Keys that are taken or needed for typing are refused.
    let before = keys(&mut app);
    record(&mut app, "ctrl-w");
    assert_eq!(keys(&mut app), before);
    app.press("x");
    assert_eq!(keys(&mut app), before);
    app.press("escape");
    assert_eq!(tabs(&mut app), 2);
    // So are those that rows need.
    record_for(&mut app, "grid.copy", "ctrl-a");
    app.press("escape");
    app.update(|_, cx| assert!(!commands::is_changed("grid.copy", cx)));

    // They are there again after a restart, and the old ones aren't.
    let store = app.quit();
    let mut app = TestApp::start(store, &mut cx.new_app());
    app.press("ctrl-t");
    assert_eq!(tabs(&mut app), 2);
    app.press("ctrl-alt-y");
    assert_eq!(tabs(&mut app), 3);
    app.update(|_, cx| commands::reset_shortcuts(None, cx));
    app.press("ctrl-alt-y");
    assert_eq!(tabs(&mut app), 3);
    app.press("ctrl-t");
    assert_eq!(tabs(&mut app), 4);
}

#[gpui_kit::test]
fn tabs_can_stand_side_by_side(cx: &mut TestAppContext) {
    let text = |app: &mut TestApp| {
        app.update(|_, cx| {
            let editor = shell::active::<QueryEditor>(cx)?;
            Some(editor.read(cx).editor.read(cx).value().to_string())
        })
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.press("ctrl-t");
    app.input("one");
    // A single tab gets a copy.
    app.press("ctrl-\\");
    assert_eq!(app.update(|_, cx| shell::contents(cx).len()), 2);
    app.input("copy ");
    assert_eq!(text(&mut app).as_deref(), Some("onecopy "));
    // New tabs open in the group the user works in.
    app.press("ctrl-t");
    app.input("two");
    app.press("ctrl-pagedown");
    assert_eq!(text(&mut app).as_deref(), Some("onecopy "));
    app.press("ctrl-pageup");
    assert_eq!(text(&mut app).as_deref(), Some("two"));
    app.press("ctrl-alt-pagedown");
    assert_eq!(text(&mut app).as_deref(), Some("one"));
    app.press("ctrl-alt-pagedown");
    assert_eq!(text(&mut app).as_deref(), Some("two"));

    // The groups come back after a restart.
    let store = app.quit();
    let mut app = TestApp::start(store, &mut cx.new_app());
    assert_eq!(app.update(|_, cx| shell::contents(cx).len()), 3);
    app.update(|window, cx| shell::show_content(&shell::contents(cx)[0], window, cx));
    app.press("ctrl-alt-pagedown");
    let other = text(&mut app);
    app.press("ctrl-alt-pagedown");
    assert_ne!(text(&mut app), other);

    // When a group goes with its last tab, another tab is the active one.
    while text(&mut app).as_deref() != Some("one") {
        app.press("ctrl-alt-pagedown");
    }
    app.press("ctrl-w");
    assert_eq!(app.update(|_, cx| shell::contents(cx).len()), 2);
    assert!(text(&mut app).is_some_and(|text| text != "one"));
    // Moving a tab keeps what is in it.
    app.press("ctrl-shift-\\");
    let moved = text(&mut app);
    assert_eq!(app.update(|_, cx| shell::contents(cx).len()), 2);
    app.update(|window, cx| commands::run("layout.reset", window, cx));
    assert_eq!(text(&mut app), moved);
    assert_eq!(app.update(|_, cx| shell::contents(cx).len()), 2);
    let store = app.store.clone();
    assert_eq!(store.documents().list().recv_blocking().unwrap().len(), 2);
    let several = app.update(|_, cx| {
        let join = |c: &&commands::Command| c.id == "tab.join";
        let join = *crate::registry::Registry::global(cx)
            .commands
            .iter()
            .find(join)
            .unwrap();
        join.is_here(cx)
    });
    assert!(!several);
}

#[gpui_kit::test]
fn the_tab_in_front_is_in_view(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.resize(1400., 900.);
    // The last tab is in front. Its button comes right before that for a new one.
    let assert_in_view = |app: &mut TestApp, tabs: usize| {
        app.pass(Duration::from_millis(200));
        app.update(|window, _| {
            let close = window.find_all_by_label("Close tab");
            assert_eq!(close.len(), tabs);
            let (close, new) = (close[tabs - 1].bounds(), window.find("new-tab").bounds());
            assert!(
                close.right() <= new.left(),
                "{tabs} tabs: {close:?} is behind {new:?}"
            );
        });
    };
    for ix in 1..=20 {
        app.press("ctrl-t");
        assert_in_view(&mut app, ix);
    }
    app.resize(900., 900.);
    assert_in_view(&mut app, 20);
    app.resize(1400., 900.);
    assert_in_view(&mut app, 20);
}

#[gpui_kit::test]
fn a_reset_keeps_the_tab_in_front(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    for text in ["one", "two", "three"] {
        app.press("ctrl-t");
        app.input(text);
    }
    app.press("ctrl-shift-\\");
    app.update(|window, cx| commands::run("layout.reset", window, cx));
    app.input("in ");
    let text = app.update(|_, cx| {
        let editor = shell::active::<QueryEditor>(cx).unwrap();
        editor.read(cx).editor.read(cx).value().to_string()
    });
    assert_eq!(text, "threein ");
}

#[gpui_kit::test]
fn colors_and_sizes_follow_the_settings(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let background = |app: &mut TestApp| app.update(|_, cx| Theme::global(cx).background);
    let light = background(&mut app);
    app.update(|_, cx| settings::set("appearance.theme", Some("dark"), cx));
    let dark = background(&mut app);
    assert_ne!(light, dark);
    app.update(|_, cx| {
        let theme = Theme::global(cx);
        assert_eq!(theme.table_head_foreground, theme.muted_foreground);
        settings::set("appearance.dark", Some("nord"), cx);
        settings::set("appearance.interface_size", Some(20), cx);
        settings::set("appearance.editor_size", Some(900), cx);
        settings::set("appearance.editor_font", Some("No such mono font"), cx);
    });
    assert_ne!(background(&mut app), dark);
    app.update(|_, cx| {
        let theme = Theme::global(cx);
        assert_eq!(theme.font_size, px(20.));
        assert_eq!(theme.mono_font_size, px(32.));
        assert_ne!(theme.mono_font_family, "No such mono font");
    });
    // A scheme that is gone is the same as none.
    app.update(|_, cx| settings::set("appearance.dark", Some("gone"), cx));
    assert_eq!(background(&mut app), dark);
}

#[gpui_kit::test]
fn a_tab_in_another_group_asks_before_it_closes(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let text = |app: &mut TestApp| {
        app.update(|_, cx| {
            let editor = shell::active::<QueryEditor>(cx).unwrap();
            editor.read(cx).editor.read(cx).value().to_string()
        })
    };
    let count = |app: &mut TestApp| app.update(|_, cx| shell::contents(cx).len());
    app.press("ctrl-t");
    app.input("left");
    // A file that holds something else than the tab does.
    let file = json!({ "file": { "path": "/nowhere/report.sql", "hash": 1 } });
    let saved = Saved {
        state: file,
        text: "right".into(),
        ..Saved::default()
    };
    let editor = app.update(|window, cx| shell::open::<QueryEditor>(saved, window, cx));
    app.wait(|_, cx| editor.read(cx).closing(cx).is_some());
    app.press("ctrl-\\");
    // An answer of no leaves everything as it is, and typing goes on there.
    app.press("ctrl-w");
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("escape");
    app.wait(|window, cx| !window.has_active_dialog(cx));
    app.update(|_, _| ());
    app.pass(Duration::from_millis(500));
    app.input("x");
    assert!(text(&mut app).contains('x'));
    assert_eq!(count(&mut app), 2);
    // Yes takes the group away with its last tab, and the other one is active.
    app.press("ctrl-w");
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("tab");
    app.press("enter");
    app.wait(|_, cx| shell::contents(cx).len() == 1);
    assert_eq!(text(&mut app), "left");
    app.update(|_, _| ());
    app.pass(Duration::from_millis(500));
    app.input("y");
    assert_eq!(text(&mut app), "lefty");
}

#[gpui_kit::test]
fn after_closing_the_tab_on_show_is_the_active_one(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    for text in ["one", "two", "three"] {
        app.press("ctrl-t");
        app.input(text);
    }
    let shown = |app: &mut TestApp| {
        app.update(|_, cx| {
            let active = shell::active::<QueryEditor>(cx).unwrap();
            let shown = shell::shown_contents(cx);
            assert_eq!(shown.len(), 1);
            assert_eq!(shown[0].downcast::<QueryEditor>().as_ref(), Some(&active));
            active.read(cx).editor.read(cx).value().to_string()
        })
    };
    app.press("ctrl-pagedown");
    assert_eq!(shown(&mut app), "one");
    app.press("ctrl-w");
    app.input("!");
    // The one that was used before.
    assert_eq!(shown(&mut app), "three!");
    app.press("ctrl-w");
    app.input("?");
    assert_eq!(shown(&mut app), "two?");
}

/// The palette takes a moment to close, and nothing has the focus until then.
#[gpui_kit::test]
fn commands_work_while_the_palette_closes(cx: &mut TestAppContext) {
    let closing = |cx: &mut TestAppContext| {
        let mut app = TestApp::start(Store::in_memory(), cx);
        app.press("ctrl-shift-p");
        app.input("New query");
        app.pass(Duration::from_millis(300));
        app.press("enter");
        let titles = app.update(|_, cx| {
            let contents = shell::contents(cx).into_iter();
            contents.map(|tab| tab.title(cx)).collect::<Vec<_>>()
        });
        assert_eq!(titles.len(), 1, "{titles:?}");
        app
    };
    // macOS has the menu at the top of the screen.
    let ways: &[bool] = match cfg!(target_os = "macos") {
        true => &[],
        false => &[true, false],
    };
    for wait in [0, 100, 1000] {
        for &with_mouse in ways {
            let mut app = closing(cx);
            app.pass(Duration::from_millis(wait));
            app.update(|window, cx| window.click("main-menu", cx));
            app.update(|window, cx| {
                if with_mouse {
                    let entry = window.find_by_label("Settings").path().last().cloned();
                    window.within("popup-menu").click(entry.unwrap(), cx);
                } else {
                    // The third from below.
                    for key in ["up", "up", "up", "enter"] {
                        window.press(key, cx);
                    }
                }
            });
            let tabs = app.update(|_, cx| shell::contents(cx).len());
            assert_eq!(tabs, 2, "after {wait} ms, with the mouse: {with_mouse}");
        }
        let mut app = closing(cx);
        app.pass(Duration::from_millis(wait));
        app.press("ctrl-t");
        assert_eq!(app.update(|_, cx| shell::contents(cx).len()), 2);
    }
    // But never behind an open dialog.
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.press("ctrl-shift-p");
    app.press("ctrl-t");
    app.pass(Duration::from_millis(1000));
    assert_eq!(app.update(|_, cx| shell::contents(cx).len()), 0);
}

#[gpui_kit::test]
fn menus_use_the_height_of_the_window(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    // Only what the user made is ever this long.
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            for ix in 0..25 {
                let url = parse_url("postgres://a@localhost/b").unwrap().0;
                let mut profile = ConnectionProfile::new(url);
                profile.name = format!("Number {ix}");
                connections.save(profile, cx);
            }
        });
    });
    app.pass(Duration::from_millis(500));
    // How many entries there are, how many are in view, and the bar that says
    // so if some aren't.
    let mut open = |height: f32| {
        app.resize(1000., height);
        app.update(|window, cx| window.click("connection", cx));
        app.pass(Duration::from_millis(500));
        let menu = app.update(|window, cx| {
            let items = window.find_all_by_role(Role::MenuItem);
            let menu = window.find_all_by_role(Role::Menu)[0].bounds();
            let items = items
                .iter()
                .filter(|item| menu.contains(&item.bounds().origin));
            let seen = items
                .filter(|item| item.bounds().bottom() <= menu.bottom())
                .count();
            let mode = base::Theme::global(cx).scrollbar.mode();
            (menu.size.height, seen, mode)
        });
        app.press("escape");
        menu
    };
    let (high, all, _) = open(1400.);
    assert!(high > px(450.) && all > 15, "{high} {all}");
    let (low, some, mode) = open(400.);
    assert!(
        low > px(350.) && low < px(400.) && some < all,
        "{low} {some}"
    );
    assert_eq!(mode, ScrollbarMode::Always);
}

#[gpui_kit::test]
fn commands_know_where_they_work(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let here =
        |app: &mut TestApp, id| app.update(|_, cx| commands::find(id, cx).unwrap().is_here(cx));
    assert!(here(&mut app, "query.new") && here(&mut app, "settings.open"));
    for id in [
        "query.run",
        "grid.save",
        "table.count",
        "chart.open",
        "tab.close",
    ] {
        assert!(!here(&mut app, id), "{id}");
    }
    app.press("ctrl-t");
    assert!(here(&mut app, "query.run") && here(&mut app, "tab.close"));
    assert!(!here(&mut app, "table.count"));
    // Whoever can't use one now reads where it would work.
    app.update(|_, cx| {
        for command in &Registry::global(cx).commands {
            assert!(
                command.is_here(cx) || !command.place.title.is_empty(),
                "{}",
                command.id
            );
        }
    });
}

/// macOS has the menus at the top of the screen.
#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn the_main_menu_is_short(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(|window, cx| window.click("main-menu", cx));
    app.pass(Duration::from_millis(300));
    let entries = app.update(|window, _| window.find_all_by_role(Role::MenuItem).len());
    assert_eq!(entries, 6);
}

#[gpui_kit::test]
fn a_drawer_closes_with_escape_or_when_it_is_done(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let done = Rc::new(Cell::new(0));
    let open = |app: &mut TestApp| {
        let done = done.clone();
        app.update(|window, cx| {
            let drawer = ui::Drawer::new("Export", |_, _| "What to export")
                .about("sales.orders")
                .buttons(|_, _| ui::drawer_buttons("Export now"))
                .on_ok(move |_, _| {
                    done.set(done.get() + 1);
                    true
                });
            ui::open_drawer(drawer, window, cx);
        });
        app.pass(Duration::from_millis(500));
        assert!(app.update(|window, cx| window.has_active_dialog(cx)));
    };
    let is_open = |app: &mut TestApp| {
        app.pass(Duration::from_millis(500));
        app.update(|window, cx| window.has_active_dialog(cx))
    };
    open(&mut app);
    app.press("escape");
    assert!(!is_open(&mut app));
    assert_eq!(done.get(), 0);
    open(&mut app);
    app.click_label("Cancel");
    assert!(!is_open(&mut app));
    assert_eq!(done.get(), 0);
    open(&mut app);
    app.click_label("Export now");
    assert!(!is_open(&mut app));
    assert_eq!(done.get(), 1);
}

#[gpui_kit::test]
fn a_stray_click_only_closes_a_drawer_without_input(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    for stays in [false, true] {
        app.update(|window, cx| {
            let drawer = ui::Drawer::new("Import", |_, _| "What to import");
            let drawer = if stays { drawer.stays() } else { drawer };
            ui::open_drawer(drawer, window, cx);
        });
        app.pass(Duration::from_millis(500));
        app.click_at(gpui_kit::point(px(20.), px(300.)));
        app.pass(Duration::from_millis(500));
        assert_eq!(app.update(|window, cx| window.has_active_dialog(cx)), stays);
    }
}

#[gpui_kit::test]
fn the_start_page_has_no_names_of_panels(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let has_names = |app: &mut TestApp| {
        app.update(|_, _| ());
        app.update(|window, _| window.try_find("panel-transfers").is_some())
    };
    assert!(!has_names(&mut app));
    // Its command still works, and brings them all.
    app.update(|window, cx| commands::run("history", window, cx));
    assert!(has_names(&mut app));
    // Its name hides it again.
    app.update(|window, cx| window.click("panel-history", cx));
    app.pass(Duration::from_millis(300));
    assert!(!has_names(&mut app));
    app.press("ctrl-t");
    assert!(has_names(&mut app));
}
