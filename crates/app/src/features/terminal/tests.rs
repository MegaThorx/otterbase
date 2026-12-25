use std::time::Duration;

#[cfg(unix)]
use gpui_kit::{ClipboardItem, Focusable as _};
use gpui_kit::{Entity, TestAppContext};
use otterbase_core::{ConnectionProfile, parse_url};
use otterbase_store::Store;

use super::{Terminals, open, session::Session, session::State, view::TerminalView};
use crate::{
    registry::commands,
    shell,
    tests::{TestApp, connect, connect_to},
};

#[cfg(unix)]
fn start_shell(app: &mut TestApp) -> Entity<TerminalView> {
    app.update(|window, cx| open(None, window, cx));
    let view = shown(app);
    let session = app.update(|_, cx| view.read(cx).session.clone());
    app.wait(|_, cx| session.read(cx).state == State::Running);
    app.wait(|_, cx| session.read(cx).text().trim() == "$");
    view
}

fn shown(app: &mut TestApp) -> Entity<TerminalView> {
    app.update(|_, cx| shell::tool::<Terminals>(cx).unwrap().read(cx).shown())
        .unwrap()
}

fn text(app: &mut TestApp) -> String {
    let view = shown(app);
    app.update(|_, cx| view.read(cx).session.read(cx).text())
}

#[track_caller]
fn wait_for(app: &mut TestApp, wanted: &str) {
    let view = shown(app);
    app.wait_or(
        |_, cx| view.read(cx).session.read(cx).text().contains(wanted),
        |_, cx| view.read(cx).session.read(cx).text(),
    );
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_shell_runs(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let view = start_shell(&mut app);
    app.input("echo $((6 * 7)) $TERM");
    app.press("enter");
    wait_for(&mut app, "42 xterm-256color");
    // Its size is that of the panel, not what it started with.
    app.input("stty size\r");
    let screen = app.update(|_, cx| view.read(cx).session.read(cx).screen.clone());
    let size = {
        use alacritty_terminal::grid::Dimensions as _;
        let screen = screen.lock();
        format!("{} {}", screen.screen_lines(), screen.columns())
    };
    assert_ne!(size, "24 80");
    wait_for(&mut app, &size);
    // Leaving it closes the terminal.
    app.press_exactly("ctrl-d");
    app.wait(|_, cx| {
        let tool = shell::tool::<Terminals>(cx).unwrap();
        tool.read(cx).shown().is_none()
    });
}

/// `ctrl-w` closes a tab everywhere else, and `ctrl-p` opens a dialog.
#[cfg(unix)]
#[gpui_kit::test]
fn the_shell_gets_its_keys_and_the_app_the_rest(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.press("ctrl-t");
    let tabs = |app: &mut TestApp| app.update(|_, cx| shell::contents(cx).len());
    let view = start_shell(&mut app);
    app.input("cat -v");
    app.press("enter");
    wait_for(&mut app, "cat -v");
    // The terminal shows them by itself until the line is sent.
    for keys in ["ctrl-p", "ctrl-e", "ctrl-b", "up", "f5"] {
        app.press_exactly(keys);
    }
    // There, the system answers it with what is running.
    if !cfg!(target_os = "macos") {
        app.press_exactly("ctrl-t");
    }
    app.press("enter");
    wait_for(
        &mut app,
        match cfg!(target_os = "macos") {
            true => "^P^E^B^[[A^[[15~",
            false => "^P^E^B^[[A^[[15~^T",
        },
    );
    assert_eq!(tabs(&mut app), 1);
    app.press_exactly("ctrl-c");
    // These lead out and back in.
    app.press("ctrl-`");
    let is_focused = |window: &mut gpui_kit::Window, cx: &mut gpui_kit::App| {
        view.focus_handle(cx).is_focused(window)
    };
    assert!(!app.update(is_focused));
    app.input("select 1");
    app.press("ctrl-`");
    assert!(app.update(is_focused));
    app.press("ctrl-shift-p");
    app.input("New query");
    app.pass(Duration::from_millis(300));
    app.press("enter");
    app.pass(Duration::from_millis(1000));
    assert_eq!(tabs(&mut app), 2);
}

#[cfg(unix)]
#[gpui_kit::test]
fn copies_and_pastes(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let view = start_shell(&mut app);
    app.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("echo one\necho two\n".into()));
    });
    app.press("ctrl-shift-v");
    wait_for(&mut app, "one\n");
    app.press("enter");
    wait_for(&mut app, "two\n");
    app.update(|_, cx| view.update(cx, |view, cx| view.select_all(cx)));
    app.press("ctrl-shift-c");
    let copied = app.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert!(copied.unwrap().contains("echo one"));
}

#[cfg(unix)]
#[gpui_kit::test]
fn finds_links_and_scrolls_back(cx: &mut TestAppContext) {
    use alacritty_terminal::{
        grid::Scroll,
        index::{Column, Line, Point},
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    let view = start_shell(&mut app);
    app.input("clear; echo see https://otterbase.dev/a.\r");
    let session = app.update(|_, cx| view.read(cx).session.clone());
    // What was typed says the same until it is cleared away.
    app.wait(|_, cx| {
        let text = session.read(cx).text();
        text.starts_with("see https://otterbase.dev/a.\n")
    });
    app.update(|_, cx| {
        let link = |column| {
            let at = Point::new(Line(0), Column(column));
            session.read(cx).link_at(at).map(|(uri, ..)| uri)
        };
        assert_eq!(link(8).unwrap(), "https://otterbase.dev/a");
        assert_eq!(link(1), None);
    });
    app.input("i=0; while [ $i -lt 300 ]; do i=$((i+1)); echo line $i; done\r");
    wait_for(&mut app, "line 300");
    let offset = |session: &Entity<Session>, cx: &gpui_kit::App| {
        session.read(cx).screen.lock().grid().display_offset()
    };
    app.press("shift-pageup");
    assert!(app.update(|_, cx| offset(&session, cx)) > 0);
    app.update(|_, cx| session.update(cx, |session, cx| session.scroll(Scroll::Top, cx)));
    assert!(app.update(|_, cx| offset(&session, cx)) > 250);
    // Typing goes back to where it can be seen.
    app.input("x");
    assert_eq!(app.update(|_, cx| offset(&session, cx)), 0);
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_program_that_fails_says_so(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let view = start_shell(&mut app);
    app.input("exit 3\r");
    let session = app.update(|_, cx| view.read(cx).session.clone());
    app.wait(|_, cx| session.read(cx).state == State::Ended(Some(3)));
    assert_eq!(shown(&mut app), view);
}

#[gpui_kit::test]
fn psql_connects_and_a_missing_one_is_explained(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(id) = connect(&mut app) else { return };
    app.update(|_, cx| super::PROGRAMS.set("/nowhere".into(), cx));
    app.update(|_, cx| {
        let connections = crate::state::State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.set_active(id, cx));
    });
    app.update(|window, cx| commands::run("terminal.client", window, cx));
    let session = shown(&mut app);
    let session = app.update(|_, cx| session.read(cx).session.clone());
    app.wait(|_, cx| matches!(&session.read(cx).state, State::Failed(_)));
    app.update(|_, cx| {
        let State::Failed(why) = session.read(cx).state.clone() else {
            unreachable!()
        };
        assert_eq!(why, "psql wasn't found in /nowhere.");
    });

    app.update(|_, cx| super::PROGRAMS.set(String::new(), cx));
    app.update(|window, cx| open(Some(id), window, cx));
    let session = shown(&mut app);
    let session = app.update(|_, cx| session.read(cx).session.clone());
    app.wait(|_, cx| session.read(cx).state != State::Starting);
    if let State::Failed(why) = app.update(|_, cx| session.read(cx).state.clone()) {
        eprintln!("SKIPPED: {why}");
        return;
    }
    // Spaces at the end of a line aren't part of the text.
    wait_for(&mut app, "=#");
    app.input("\\pset pager off\r");
    app.input("select 40 + 2 as answer;\r");
    wait_for(&mut app, "42");
    assert!(text(&mut app).contains("answer"));
}

/// Each server with the program that belongs to it.
#[gpui_kit::test]
fn mysql_and_mariadb_connect(cx: &mut TestAppContext) {
    let Some(folders) = std::env::var_os("OTTERBASE_TEST_MYSQL_TOOLS") else {
        return eprintln!("SKIPPED: OTTERBASE_TEST_MYSQL_TOOLS is not set");
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    for (at, name) in ["MYSQL", "MARIADB"].into_iter().enumerate() {
        let Ok(url) = std::env::var(format!("OTTERBASE_TEST_{name}_URL")) else {
            eprintln!("SKIPPED: OTTERBASE_TEST_{name}_URL is not set");
            continue;
        };
        let id = connect_to(&mut app, ConnectionProfile::new(parse_url(&url).unwrap().0));
        let folder = std::env::split_paths(&folders).nth(at).unwrap();
        let folder = folder.to_str().unwrap().to_owned();
        app.update(|_, cx| super::MYSQL_PROGRAMS.set(folder, cx));
        app.update(|window, cx| open(Some(id), window, cx));
        wait_for(&mut app, "Type 'help;'");
        assert!(text(&mut app).contains(["mysql>", "MariaDB ["][at]));
        app.input("select 40 + 2 as answer;\r");
        wait_for(&mut app, "|     42 |");
    }
}

/// Nothing starts by itself when the app comes back.
#[cfg(unix)]
#[gpui_kit::test]
fn a_restored_panel_waits(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    start_shell(&mut app);
    let store = app.quit();
    let mut app = TestApp::start(store, &mut cx.new_app());
    app.update(|_, cx| {
        let tool = shell::tool::<Terminals>(cx).expect("the panel is back");
        assert!(tool.read(cx).shown().is_none());
    });
}

/// As people do it, not through the setting itself.
#[gpui_kit::test]
fn the_folder_of_psql_can_be_typed(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(|window, cx| commands::run("settings.open", window, cx));
    app.pass(Duration::from_millis(50));
    // The name of the panel below comes with it.
    app.click_label_in("settings", "Terminal");
    app.click_label("Folder of psql");
    // This draws between the keys, before anybody hears of the change.
    app.input("/opt/pg");
    app.pass(Duration::from_millis(50));
    assert_eq!(app.update(|_, cx| super::PROGRAMS.get(cx)), "/opt/pg");
}

/// The connection is still open from before.
#[gpui_kit::test]
fn a_connection_made_read_only_gives_a_read_only_session(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some(id) = connect(&mut app) else { return };
    app.update(|_, cx| {
        let connections = crate::state::State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            let mut profile = connections.profile(id).unwrap().clone();
            profile.params.read_only = true;
            connections.save(profile, cx);
        });
    });
    app.update(|window, cx| open(Some(id), window, cx));
    let session = shown(&mut app);
    let session = app.update(|_, cx| session.read(cx).session.clone());
    app.wait(|_, cx| session.read(cx).state != State::Starting);
    if let State::Failed(why) = app.update(|_, cx| session.read(cx).state.clone()) {
        eprintln!("SKIPPED: {why}");
        return;
    }
    wait_for(&mut app, "=#");
    app.input("select 'read-only ' || current_setting('transaction_read_only');\r");
    wait_for(&mut app, "read-only on");
}

/// In a folder with a space, and without what it must not see.
#[cfg(windows)]
#[gpui_kit::test]
fn programs_get_only_what_they_should(cx: &mut TestAppContext) {
    use gpui_kit::AppContext as _;

    let mut app = TestApp::start(Store::in_memory(), cx);
    let folder = tempfile::Builder::new().prefix("a b").tempdir().unwrap();
    let program = folder.path().join("cmd.exe");
    std::fs::copy(std::env::var_os("COMSPEC").unwrap(), &program).unwrap();
    assert!(std::env::var_os("OS").is_some());
    let session = app.update(|_, cx| {
        let start = super::session::Start {
            program: Some((
                program,
                ["/d", "/c", "echo", "[%OS%][%OURS%]&pause"]
                    .map(Into::into)
                    .into(),
            )),
            environment: [("OURS".to_owned(), "yes".to_owned())].into(),
            without: vec!["OS".into()],
            keep: None,
        };
        cx.new(|cx| Session::new(async { Ok(start) }, cx))
    });
    // Not PATHEXT or the like, which cmd.exe sets by itself if it is missing.
    app.wait_or(
        |_, cx| session.read(cx).text().contains("[%OS%][yes]"),
        |_, cx| session.read(cx).text(),
    );
    assert!(std::env::var_os("OS").is_some());
}
