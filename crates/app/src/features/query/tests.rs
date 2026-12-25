//! Query tabs in the whole app. Those that need a server do nothing without
//! OTTERBASE_TEST_URL.

use std::time::Duration;

use gpui_kit::{Entity, TestAppContext, component::WindowExt as _, test::TestWindowExt as _};

use otterbase_core::{ConnectionProfile, Environment, Origin, TransactionState, parse_url};
use otterbase_store::{HistoryFilter, Snippet, Store};
use uuid::Uuid;

use super::{QueryEditor, What, files, open};
use crate::{features::snippets, registry::Document as _, shell, state::State, tests::TestApp};

fn text(app: &mut TestApp, editor: &Entity<QueryEditor>) -> String {
    app.update(|_, cx| editor.read(cx).editor.read(cx).value().to_string())
}

fn select(app: &mut TestApp, editor: &Entity<QueryEditor>, range: std::ops::Range<usize>) {
    app.update(|_, cx| {
        let editor = editor.read(cx).editor.clone();
        editor.update(cx, |editor, cx| editor.set_selected_range(range, cx));
    });
}

fn tab(app: &mut TestApp, sql: &str) -> Entity<QueryEditor> {
    let editor = app.update(|window, cx| open(sql, None, window, cx));
    app.update(|window, cx| {
        let editor = editor.read(cx).editor.clone();
        editor.update(cx, |editor, cx| editor.focus(window, cx));
    });
    editor
}

#[gpui_kit::test]
fn formats_and_comments(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let editor = tab(&mut app, "select a,b from t where x=1");
    app.press("alt-shift-f");
    app.wait(|_, cx| {
        let text = editor.read(cx).editor.read(cx).value();
        text.contains('\n')
    });
    let formatted = text(&mut app, &editor);
    assert!(formatted.contains("x = 1"), "{formatted}");
    // One step back undoes all of it.
    app.press("ctrl-z");
    assert_eq!(text(&mut app, &editor), "select a,b from t where x=1");

    app.press("ctrl-/");
    assert_eq!(text(&mut app, &editor), "-- select a,b from t where x=1");
    app.press("ctrl-/");
    assert_eq!(text(&mut app, &editor), "select a,b from t where x=1");

    // Something unfinished stays as it is.
    let editor = tab(&mut app, "select 'a,b   from t");
    app.press("alt-shift-f");
    app.wait(|_, _| true);
    assert_eq!(text(&mut app, &editor), "select 'a,b   from t");
}

#[gpui_kit::test]
fn completes_while_typing(cx: &mut TestAppContext) {
    let store = Store::in_memory();
    let snippet = Snippet {
        id: Uuid::new_v4(),
        name: "Count rows".into(),
        folder: String::new(),
        abbreviation: Some("cnt".into()),
        sql: "select count(*) from ${table} where ${table}.id > ${id}${cursor}".into(),
        connection_id: None,
    };
    drop(store.snippets().save(&snippet));
    let mut app = TestApp::start(store, cx);
    app.wait(|_, cx| !snippets::abbreviations(None, cx).is_empty());

    // Other characters before the cursor don't move anything.
    let editor = tab(&mut app, "select 'é🦦'; ");
    let end = text(&mut app, &editor).len();
    select(&mut app, &editor, end..end);
    for c in ["c", "n", "t"] {
        app.input(c);
    }
    let shown = editor.clone();
    app.wait(move |_, cx| !shown.read(cx).follow.is_empty());
    app.press("enter");
    assert_eq!(
        text(&mut app, &editor),
        "select 'é🦦'; select count(*) from table where table.id > id"
    );
    // Both places with the same name change together.
    app.input("a");
    app.press("tab");
    app.input("7");
    app.press("tab");
    app.input(";");
    assert_eq!(
        text(&mut app, &editor),
        "select 'é🦦'; select count(*) from a where a.id > 7;"
    );

    // Tab takes what the list offers, too.
    let editor = tab(&mut app, "");
    for c in ["c", "n", "t"] {
        app.input(c);
    }
    let shown = editor.clone();
    app.wait(move |_, cx| {
        let editor = shown.read(cx).editor.read(cx);
        editor.completion_menu_state().open
    });
    app.press("tab");
    let inserted = editor.clone();
    app.wait(move |_, cx| {
        let editor = inserted.read(cx).editor.read(cx);
        editor.value().starts_with("select")
    });
    assert_eq!(
        text(&mut app, &editor),
        "select count(*) from table where table.id > id"
    );
}

#[gpui_kit::test]
fn files_and_names(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let folder = std::env::temp_dir().join(format!("otterbase-{}", Uuid::new_v4()));
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("report.sql");

    let editor = tab(&mut app, "select 1");
    let written = path.clone();
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.write_file(written, cx)));
    app.wait(|_, cx| editor.read(cx).title(cx) == "report.sql");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "select 1");
    app.input("-- ");
    app.wait(|_, cx| editor.read(cx).title(cx) == "• report.sql");
    assert!(app.update(|_, cx| editor.read(cx).closing(cx).is_some()));
    app.press("ctrl-s");
    app.wait(|_, cx| !editor.read(cx).unsaved);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, text(&mut app, &editor));

    // Another program wins until the user says otherwise.
    std::fs::write(&path, "select 2").unwrap();
    app.input("x");
    app.wait(|_, cx| editor.read(cx).unsaved);
    app.press("ctrl-s");
    app.wait(|window, cx| window.has_active_dialog(cx));
    // Enter alone is the harmless answer.
    app.press("enter");
    app.wait(|window, cx| !window.has_active_dialog(cx));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "select 2");
    app.press("ctrl-s");
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("tab");
    app.press("enter");
    app.wait(|_, cx| !editor.read(cx).unsaved);
    assert_ne!(std::fs::read_to_string(&path).unwrap(), "select 2");

    app.update(|_, cx| editor.update(cx, |editor, cx| editor.set_name("Mine".into(), cx)));
    let store = app.quit();
    let mut app = TestApp::start(store, &mut cx.new_app());
    let editor = app
        .update(|_, cx| shell::active::<QueryEditor>(cx))
        .unwrap();
    app.update(|_, cx| {
        let editor = editor.read(cx);
        assert_eq!(editor.title(cx), "Mine");
        assert!(!files::changed_meanwhile(editor.file.as_ref().unwrap()));
    });
    std::fs::remove_dir_all(folder).unwrap();
}

#[gpui_kit::test]
fn every_text_command_works_from_the_keyboard(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let editor = tab(&mut app, "sel");
    select(&mut app, &editor, 3..3);
    app.press("ctrl-space");
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.pass(std::time::Duration::from_millis(50));
        app.update(|_, _| ());
    }
    app.press("enter");
    let completed = text(&mut app, &editor);
    assert!(completed.starts_with("select"), "{completed}");
    app.press("ctrl-/");
    assert!(text(&mut app, &editor).starts_with("-- select"));
    app.press("ctrl-/");
    app.press("alt-shift-f");
    assert!(text(&mut app, &editor).to_lowercase().starts_with("select"));
}

#[gpui_kit::test]
fn renaming_gives_the_focus_back(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let editor = tab(&mut app, "a");
    select(&mut app, &editor, 1..1);
    app.press("f2");
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.input("Mine");
    app.press("enter");
    app.wait(|window, cx| !window.has_active_dialog(cx));
    app.update(|_, cx| assert_eq!(editor.read(cx).title(cx), "Mine"));
    // The dialog fades out first.
    app.update(|_, _| ());
    app.pass(std::time::Duration::from_millis(500));
    app.input("b");
    assert_eq!(text(&mut app, &editor), "ab");
}

#[gpui_kit::test]
fn opens_files(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let path = std::env::temp_dir().join(format!("otterbase-{}.sql", Uuid::new_v4()));
    std::fs::write(&path, "\u{feff}select 1;\r\nselect 'é';").unwrap();
    let paths = vec![path.clone(), path.with_extension("missing")];
    app.update(|window, cx| super::open_files(paths, window, cx));
    app.wait(|_, cx| shell::active::<QueryEditor>(cx).is_some());
    let editor = app
        .update(|_, cx| shell::active::<QueryEditor>(cx))
        .unwrap();
    assert_eq!(text(&mut app, &editor), "select 1;\nselect 'é';");
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    app.wait(|_, _| true);
    app.update(|_, cx| {
        assert_eq!(editor.read(cx).title(cx), name);
        assert!(editor.read(cx).closing(cx).is_none());
    });
    std::fs::remove_file(path).unwrap();
}

#[gpui_kit::test]
fn tab_is_tab_again_after_leaving_a_snippet(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let editor = tab(&mut app, "\n");
    select(&mut app, &editor, 1..1);
    let sql = "select ${a}, ${b}";
    app.update(|window, cx| {
        editor.update(cx, |editor, cx| editor.insert_snippet(sql, window, cx));
    });
    select(&mut app, &editor, 0..0);
    app.press("tab");
    app.input("x");
    let text = text(&mut app, &editor);
    assert!(text.trim_start().starts_with('x'), "{text}");
    assert!(text.ends_with("\nselect a, b"), "{text}");
}

#[gpui_kit::test]
fn the_cursor_comes_back(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let editor = tab(&mut app, "select 1;\nselect 2;");
    select(&mut app, &editor, 10..16);
    let store = app.quit();
    let mut app = TestApp::start(store, &mut cx.new_app());
    let editor = app
        .update(|_, cx| shell::active::<QueryEditor>(cx))
        .unwrap();
    let range = app.update(|_, cx| editor.read(cx).editor.read(cx).selected_range());
    assert_eq!(range, 10..16);
}

/// The app with a connection, if there is a server.
fn connected(cx: &mut TestAppContext) -> Option<(TestApp, Uuid)> {
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        eprintln!("skipped: OTTERBASE_TEST_URL is not set");
        return None;
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    let id = profile.id;
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            connections.save(profile, cx);
            connections.set_active(id, cx);
        });
    });
    Some((app, id))
}

fn run(app: &mut TestApp, editor: &Entity<QueryEditor>, sql: &str, what: What) {
    app.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            let state = editor.editor.clone();
            state.update(cx, |state, cx| state.set_value(sql.to_owned(), window, cx));
            editor.run_part(what, cx);
            assert!(editor.is_running(cx));
        });
    });
    let editor = editor.clone();
    app.wait(move |_, cx| !editor.read(cx).is_busy(cx));
}

fn titles(app: &mut TestApp, editor: &Entity<QueryEditor>) -> Vec<String> {
    app.update(|_, cx| editor.read(cx).outcome.read(cx).titles())
}

fn messages(app: &mut TestApp, editor: &Entity<QueryEditor>) -> Vec<String> {
    app.update(|_, cx| editor.read(cx).outcome.read(cx).texts())
}

#[gpui_kit::test]
fn shows_a_tab_for_each_result(cx: &mut TestAppContext) {
    let Some((mut app, _)) = connected(cx) else {
        return;
    };
    let editor = tab(&mut app, "");
    let sql = "select 1 as a; select * from pg_class limit 2; \
               do $$ begin raise notice 'hi there'; end $$; select 3 / 0";
    run(&mut app, &editor, sql, What::All);
    assert_eq!(titles(&mut app, &editor).len(), 2);
    assert_eq!(titles(&mut app, &editor)[1], "pg_class");
    let said = messages(&mut app, &editor);
    assert!(
        said.iter().any(|text| text == "NOTICE: hi there"),
        "{said:?}"
    );
    assert!(
        said.last().unwrap().contains("division by zero"),
        "{said:?}"
    );

    // A pinned result survives the next run, others don't.
    app.update(|_, cx| {
        let outcome = editor.read(cx).outcome.clone();
        outcome.update(cx, |outcome, cx| outcome.pin(1, cx));
    });
    run(&mut app, &editor, "select 5 as five", What::Statement);
    assert_eq!(titles(&mut app, &editor), ["pg_class", "select 5 as five"]);

    // The place of an error is marked, wherever the statement stands.
    let sql = "select 1;\n\nselect nothing_here from pg_class;";
    app.update(|window, cx| {
        let state = editor.read(cx).editor.clone();
        state.update(cx, |state, cx| {
            state.set_value(sql.to_owned(), window, cx);
            state.set_selected_range(20..20, cx);
        });
        editor.update(cx, |editor, cx| editor.run_part(What::Statement, cx));
    });
    let state = app.update(|_, cx| editor.read(cx).editor.clone());
    app.wait(|_, cx| state.update(cx, |state, _| !state.diagnostics_mut().unwrap().is_empty()));
}

#[gpui_kit::test]
fn a_waiting_result_never_blocks(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;

    let Some((mut app, _)) = connected(cx) else {
        return;
    };
    let editor = tab(&mut app, "");
    let long = "select * from generate_series(1, 100000)";
    run(&mut app, &editor, long, What::All);
    assert!(app.update(|_, cx| editor.read(cx).is_running(cx)));
    // It can be run again, and stopping it is only behind the “…”.
    app.wait(|_, cx| !editor.read(cx).is_busy(cx));
    app.update(|window, cx| {
        window.find_by_label("Run");
        let entries = super::toolbar::more(&editor.downgrade(), cx);
        assert!(
            entries
                .iter()
                .any(|entry| entry.title == "Stop reading rows")
        );
    });
    app.update(|_, cx| {
        let outcome = editor.read(cx).outcome.clone();
        outcome.update(cx, |outcome, cx| outcome.pin(0, cx));
    });
    run(&mut app, &editor, "select 1", What::All);
    app.wait(|_, cx| !editor.read(cx).is_running(cx));
    let rows = app.update(|_, cx| {
        let views = editor.read(cx).outcome.read(cx).views();
        let rows = views
            .iter()
            .map(|view| view.read(cx).table.read(cx).delegate().rows());
        rows.collect::<Vec<_>>()
    });
    assert_eq!(rows, [10_000, 1]);
    let outcome = app.update(|_, cx| editor.read(cx).outcome.clone());
    app.update(|_, cx| outcome.update(cx, |outcome, cx| outcome.close_result(0, cx)));
    assert_eq!(titles(&mut app, &editor), ["select 1"]);
    // Closing a tab in the middle of a result is fine, too.
    run(&mut app, &editor, long, What::All);
    app.press("ctrl-w");
    assert!(app.update(|_, cx| shell::documents(cx).read(cx).is_empty()));
}

#[gpui_kit::test]
fn commits_by_hand(cx: &mut TestAppContext) {
    let Some((mut app, _)) = connected(cx) else {
        return;
    };
    let schema = format!("editor_{}", Uuid::new_v4().simple());
    let editor = tab(&mut app, "");
    run(
        &mut app,
        &editor,
        &format!("create schema {schema}"),
        What::All,
    );
    run(
        &mut app,
        &editor,
        &format!("create table {schema}.t (id int)"),
        What::All,
    );
    let state = |app: &mut TestApp| app.update(|_, cx| editor.read(cx).transaction);
    assert_eq!(state(&mut app), TransactionState::None);

    app.update(|_, cx| editor.update(cx, |editor, _| editor.manual_commit = true));
    let insert = format!("insert into {schema}.t values (1)");
    run(&mut app, &editor, &insert, What::All);
    assert_eq!(state(&mut app), TransactionState::Open);
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.roll_back(cx)));
    app.wait(|_, cx| editor.read(cx).ending.is_none());
    assert_eq!(state(&mut app), TransactionState::None);

    run(&mut app, &editor, &insert, What::All);
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.commit(cx)));
    app.wait(|_, cx| editor.read(cx).ending.is_none());
    assert_eq!(state(&mut app), TransactionState::None);

    run(&mut app, &editor, "select 1 / 0", What::All);
    assert_eq!(state(&mut app), TransactionState::Failed);
    assert!(!app.update(|_, cx| editor.read(cx).can_commit(cx)));
    // Closing asks first, and Escape means no.
    app.press("ctrl-w");
    assert!(!app.update(|_, cx| shell::documents(cx).read(cx).is_empty()));
    app.press("escape");
    assert!(!app.update(|_, cx| shell::documents(cx).read(cx).is_empty()));
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.roll_back(cx)));
    app.wait(|_, cx| editor.read(cx).ending.is_none());

    // The transaction is the server's, not the button's.
    app.update(|_, cx| editor.update(cx, |editor, _| editor.manual_commit = false));
    run(&mut app, &editor, "begin; select 1", What::All);
    assert_eq!(state(&mut app), TransactionState::Open);
    let count = format!("select from {schema}.t; rollback; drop schema {schema} cascade");
    run(&mut app, &editor, &count, What::All);
    assert_eq!(state(&mut app), TransactionState::None);
    let said = messages(&mut app, &editor);
    assert!(
        said.iter()
            .any(|text| text.starts_with("SELECT 1 ") || text.starts_with("1 row ")),
        "{said:?}"
    );
}

#[gpui_kit::test]
fn closing_a_tab_rolls_back(cx: &mut TestAppContext) {
    let Some((mut app, _)) = connected(cx) else {
        return;
    };
    let schema = format!("editor_{}", Uuid::new_v4().simple());
    let watcher = tab(&mut app, "");
    let create = format!("create schema {schema}; create table {schema}.t (id int)");
    run(&mut app, &watcher, &create, What::All);

    let editor = tab(&mut app, "");
    let insert = format!("begin; insert into {schema}.t values (1)");
    run(&mut app, &editor, &insert, What::All);
    app.press("ctrl-w");
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("tab");
    app.press("enter");
    app.wait(|_, cx| shell::active::<QueryEditor>(cx).as_ref() == Some(&watcher));
    drop(editor);

    // Its session ends, which takes the server a moment.
    let sessions = format!(
        "select 1 / (select count(*) from pg_stat_activity where query like '%{schema}.t values%' \
         and pid <> pg_backend_pid())"
    );
    for _ in 0..200 {
        run(&mut app, &watcher, &sessions, What::All);
        let said = messages(&mut app, &watcher);
        if said.last().unwrap().contains("division by zero") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let said = messages(&mut app, &watcher);
    assert!(
        said.last().unwrap().contains("division by zero"),
        "{said:?}"
    );
    let count = format!("select from {schema}.t");
    run(&mut app, &watcher, &count, What::All);
    let said = messages(&mut app, &watcher);
    assert!(said.last().unwrap().starts_with("SELECT 0"), "{said:?}");
    run(
        &mut app,
        &watcher,
        &format!("drop schema {schema} cascade"),
        What::All,
    );
}

#[gpui_kit::test]
fn knows_everything_once_connected(cx: &mut TestAppContext) {
    let Some((mut app, id)) = connected(cx) else {
        return;
    };
    let editor = tab(&mut app, "");
    run(
        &mut app,
        &editor,
        "set search_path to pg_catalog, x",
        What::All,
    );
    let catalogs = app.update(|_, cx| State::global(cx).catalogs.clone());
    app.wait(|_, cx| {
        let known = catalogs.read(cx).catalog(id).unwrap();
        // Other tests add and drop schemas of their own meanwhile.
        ["pg_catalog", "public"]
            .iter()
            .all(|name| known.schema(name).is_some_and(|schema| schema.loaded))
    });
    app.wait(|_, cx| editor.read(cx).completion_scope(cx).1.as_ref() == ["pg_catalog"]);
}

/// Names are needed most while the first query is written.
#[gpui_kit::test]
fn knows_names_before_anything_has_run(cx: &mut TestAppContext) {
    let Some((mut app, id)) = connected(cx) else {
        return;
    };
    let (connections, catalogs) = app.update(|_, cx| {
        let state = State::global(cx);
        (state.connections.clone(), state.catalogs.clone())
    });
    let is_known = |cx: &gpui_kit::App| {
        let known = catalogs.read(cx).catalog(id);
        known.is_some_and(|known| known.schema("public").is_some_and(|schema| schema.loaded))
    };
    // The tab is there first, as after a restart.
    let editor = tab(&mut app, "");
    app.update(|_, cx| connections.update(cx, |all, cx| drop(all.open(id, cx))));
    app.wait(|_, cx| is_known(cx));
    assert!(app.update(|_, cx| editor.read(cx).session.is_none()));

    // The connection is there first.
    app.update(|_, cx| connections.update(cx, |all, cx| all.close(id, cx)));
    app.wait(|_, cx| connections.read(cx).connection(id).is_none());
    app.press("ctrl-w");
    app.wait(|_, cx| shell::documents(cx).read(cx).is_empty());
    app.update(|_, cx| connections.update(cx, |all, cx| drop(all.open(id, cx))));
    app.wait(|_, cx| connections.read(cx).connection(id).is_some());
    app.update(|window, cx| open("", Some(id), window, cx));
    app.wait(|_, cx| is_known(cx));
}

#[gpui_kit::test]
fn asks_for_parameters(cx: &mut TestAppContext) {
    let Some((mut app, id)) = connected(cx) else {
        return;
    };
    let editor = tab(&mut app, "");
    app.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            let state = editor.editor.clone();
            let sql = "select :name || '::x' as v, 1::int";
            state.update(cx, |state, cx| state.set_value(sql, window, cx));
            editor.run(cx);
        });
    });
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.input("it's");
    app.press("enter");
    app.wait(|_, cx| !editor.read(cx).is_running(cx));
    assert_eq!(titles(&mut app, &editor).len(), 1);
    let store = app.store.clone();
    app.wait(|_, _| {
        let filter = HistoryFilter {
            connection_id: Some(id),
            ..HistoryFilter::default()
        };
        let entries = store.history().list(filter).recv_blocking().unwrap();
        entries.iter().any(|entry| entry.sql.contains("'it''s'"))
    });
    // The value is remembered with the tab.
    let saved = app.update(|_, cx| editor.read(cx).save(cx));
    assert!(saved.state["values"].to_string().contains("it's"));
}

/// What the user's tabs sent to a connection.
fn sent(app: &mut TestApp, connection: Uuid) -> Vec<String> {
    let entries = app.update(|_, cx| State::global(cx).core.log().recent());
    let entries = entries
        .iter()
        .filter(|entry| entry.profile == Some(connection) && entry.origin == Origin::User);
    entries.map(|entry| entry.sql.clone()).collect()
}

#[gpui_kit::test]
fn only_stop_and_the_time_while_it_runs(cx: &mut TestAppContext) {
    let Some((mut app, _)) = connected(cx) else {
        return;
    };
    let editor = tab(&mut app, "select pg_sleep(60)");
    let is_there =
        |app: &mut TestApp, id: &'static str| app.update(|window, _| window.try_find(id).is_some());
    assert!(is_there(&mut app, "explain") && is_there(&mut app, "query-more"));
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.run_part(What::All, cx)));
    app.wait(|_, cx| editor.read(cx).outcome.read(cx).is_busy());
    let time = |app: &mut TestApp| app.update(|_, cx| editor.read(cx).running_time(cx));
    // What is over in no time doesn't change the bar.
    assert_eq!(time(&mut app), None);
    app.pass(Duration::from_millis(300));
    assert_eq!(time(&mut app).as_deref(), Some("running"));
    app.pass(Duration::from_secs(4));
    assert_eq!(time(&mut app).as_deref(), Some("running for 4 s"));
    assert!(is_there(&mut app, "cancel"));
    for id in ["explain", "query-more", "commit-mode", "run"] {
        assert!(!is_there(&mut app, id), "{id}");
    }
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.cancel(cx)));
    app.wait(|_, cx| !editor.read(cx).is_busy(cx));
    assert_eq!(time(&mut app), None);
    assert!(is_there(&mut app, "explain") && is_there(&mut app, "run"));
}

#[gpui_kit::test]
fn quitting_asks_while_something_changes(cx: &mut TestAppContext) {
    let Some((mut app, _)) = connected(cx) else {
        return;
    };
    let editor = tab(&mut app, "");
    for (sql, asks) in [
        ("select pg_sleep(60)", false),
        ("create temp table a as select 1 from pg_sleep(60)", true),
    ] {
        app.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                let state = editor.editor.clone();
                state.update(cx, |state, cx| state.set_value(sql.to_owned(), window, cx));
                editor.run_part(What::All, cx);
            });
        });
        let running = editor.clone();
        app.wait(move |_, cx| running.read(cx).outcome.read(cx).is_busy());
        let text = app.update(|_, cx| shell::unkept(cx).join(""));
        assert_eq!(text.contains("It will be stopped"), asks, "{text}");
        if asks {
            app.press("ctrl-q");
            assert!(app.update(|window, cx| window.has_active_dialog(cx)));
            app.press("escape");
        }
        app.update(|_, cx| editor.update(cx, |editor, cx| editor.cancel(cx)));
        let stopped = editor.clone();
        app.wait(move |_, cx| !stopped.read(cx).is_busy(cx));
        assert!(app.update(|_, cx| shell::unkept(cx).is_empty()));
    }
}

#[gpui_kit::test]
fn production_is_asked_about_first(cx: &mut TestAppContext) {
    let Some((mut app, plain)) = connected(cx) else {
        return;
    };
    let schema = format!("editor_{}", Uuid::new_v4().simple());
    let free = tab(&mut app, "");
    let create = format!("create schema {schema}; create table {schema}.t (id int)");
    // Nobody asks where nothing is protected.
    run(&mut app, &free, &create, What::All);
    assert_eq!(sent(&mut app, plain).len(), 2);

    let live = app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            let mut profile = connections.profile(plain).unwrap().clone();
            profile.id = Uuid::new_v4();
            profile.name = "Live".into();
            profile.environment = Environment::Production;
            let id = profile.id;
            connections.save(profile, cx);
            connections.set_active(id, cx);
            id
        })
    });
    // Without a connection of its own, so it is about the active one.
    let editor = tab(&mut app, "");
    let ask = |app: &mut TestApp, sql: &str| {
        let sql = sql.to_owned();
        app.update(|_, cx| editor.update(cx, |editor, cx| editor.run_sql(sql, cx)));
        app.wait(|window, cx| window.has_active_dialog(cx));
    };
    let is_idle = |app: &mut TestApp| {
        app.wait(|window, cx| !window.has_active_dialog(cx) && !editor.read(cx).is_busy(cx));
    };

    let insert = format!("insert into {schema}.t values (1)");
    ask(&mut app, &insert);
    app.press("escape");
    is_idle(&mut app);
    assert_eq!(sent(&mut app, live), [""; 0]);
    assert!(app.update(|_, cx| !editor.read(cx).is_connected()));

    ask(&mut app, &insert);
    app.update(|window, cx| window.click("run-anyway", cx));
    is_idle(&mut app);
    assert_eq!(sent(&mut app, live), [insert.as_str()]);

    // A name that is wrong keeps the question open, and giving up is a no.
    let delete = format!("delete from {schema}.t");
    ask(&mut app, &delete);
    app.input("Life");
    app.press("enter");
    assert!(app.update(|window, cx| window.has_active_dialog(cx)));
    app.press("escape");
    is_idle(&mut app);
    // Cancelling the run takes the question back.
    ask(&mut app, &delete);
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.cancel(cx)));
    is_idle(&mut app);
    // Nor does anything run if only a part of it is harmless.
    ask(&mut app, &format!("select 1; {delete}"));
    app.press("escape");
    is_idle(&mut app);
    assert_eq!(sent(&mut app, live).len(), 1);

    let count = format!("select 1 / (count(*) - 1) from {schema}.t");
    run(&mut app, &free, &count, What::All);
    let said = messages(&mut app, &free);
    assert!(
        said.last().unwrap().contains("division by zero"),
        "{said:?}"
    );

    ask(&mut app, &delete);
    app.input("Live");
    app.press("enter");
    is_idle(&mut app);
    assert_eq!(sent(&mut app, live), [insert, delete]);
    let drop = format!("drop schema {schema} cascade");
    run(&mut app, &free, &drop, What::All);
}
