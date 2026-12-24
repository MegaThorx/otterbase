//! Checks, fixes, and names in the whole app. Those that need a server do
//! nothing without OTTERBASE_TEST_URL. None of them runs a query first, as
//! people don't either.

use std::time::Duration;

use gpui_kit::{Entity, TestAppContext, component::WindowExt as _};
use otterbase_store::Store;
use uuid::Uuid;

use super::{QueryEditor, open, problem_list::ProblemList, problems};
use crate::{
    features::object::ObjectTab,
    shell,
    state::State,
    tests::{self, TestApp},
};

fn tab(app: &mut TestApp, sql: &str) -> Entity<QueryEditor> {
    let editor = app.update(|window, cx| open(sql, None, window, cx));
    app.update(|window, cx| {
        let editor = editor.read(cx).editor.clone();
        editor.update(cx, |editor, cx| editor.focus(window, cx));
    });
    editor
}

fn text(app: &mut TestApp, editor: &Entity<QueryEditor>) -> String {
    app.update(|_, cx| editor.read(cx).editor.read(cx).value().to_string())
}

fn put_cursor(app: &mut TestApp, editor: &Entity<QueryEditor>, at: usize) {
    app.update(|window, cx| editor.update(cx, |this, cx| this.go_to(at, window, cx)));
}

/// Opens a connection and chooses it, as a click on it does.
fn connect(app: &mut TestApp) -> Option<Uuid> {
    let id = tests::connect(app)?;
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |all, cx| all.set_active(id, cx));
    });
    Some(id)
}

/// The marked texts and what is said about them.
fn marks(app: &mut TestApp, editor: &Entity<QueryEditor>) -> Vec<String> {
    app.update(|_, cx| {
        let this = editor.read(cx);
        let text = this.editor.read(cx).value();
        let found = this.problems().map(|one| {
            let range = one.range.clone();
            format!("{}: {}", &text[range], one.message)
        });
        let found: Vec<_> = found.collect();
        let drawn = this
            .editor
            .read(cx)
            .diagnostics()
            .map_or(0, |all| all.len());
        assert_eq!(drawn, found.len(), "all of them are drawn");
        found
    })
}

#[track_caller]
fn wait_for_marks(app: &mut TestApp, editor: &Entity<QueryEditor>, count: usize) -> Vec<String> {
    app.wait(|_, cx| editor.read(cx).problems().count() == count);
    marks(app, editor)
}

/// Gives everything that is under way the time to end.
fn settle(app: &mut TestApp) {
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(5));
        app.pass(Duration::from_millis(50));
        app.update(|_, _| ());
    }
}

/// Runs SQL as somebody else would, without the app noticing.
fn behind_the_scenes(app: &mut TestApp, id: Uuid, sql: &str) {
    let connection = app.update(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        connections.connection(id).unwrap().clone()
    });
    let session = connection.open_session().recv_blocking().unwrap().unwrap();
    let query = session.execute(sql, 100);
    while let Ok(event) = query.events().recv_blocking() {
        if let otterbase_core::QueryEvent::Failed(error) = event {
            panic!("{error}");
        }
    }
}

#[gpui_kit::test]
fn marks_mistakes_without_a_connection(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let editor = tab(
        &mut app,
        "delete from otters;\nselect * from a where b = null;\n",
    );
    let found = wait_for_marks(&mut app, &editor, 2);
    assert!(found[0].starts_with("delete"), "{found:?}");
    assert!(found[1].contains("null"), "{found:?}");

    // They move with the text, at once and without a gap.
    put_cursor(&mut app, &editor, 0);
    app.input("-- é\n");
    assert_eq!(marks(&mut app, &editor), found);

    // The list says the same, and so does the status bar.
    app.update(shell::show_tool::<ProblemList>);
    app.wait(|_, cx| shell::tool::<ProblemList>(cx).is_some());
    app.update(|_, cx| {
        let list = shell::tool::<ProblemList>(cx).unwrap();
        assert_eq!(list.read(cx).messages().len(), 2);
    });

    // Fixed with the keyboard, and undone in one step.
    let before = text(&mut app, &editor);
    put_cursor(&mut app, &editor, 0);
    app.press("f8");
    app.press("f8");
    app.press("ctrl-.");
    settle(&mut app);
    app.press("enter");
    settle(&mut app);
    assert!(text(&mut app, &editor).contains("b is null"));
    assert_eq!(wait_for_marks(&mut app, &editor, 1).len(), 1);
    app.update(|_, cx| {
        let list = shell::tool::<ProblemList>(cx).unwrap();
        assert_eq!(list.read(cx).messages().len(), 1, "the list follows");
    });
    app.press("ctrl-z");
    assert_eq!(text(&mut app, &editor), before);
    wait_for_marks(&mut app, &editor, 2);

    // Each check can be switched off.
    app.update(|_, cx| {
        for (_, setting, ..) in &problems::CHECKS {
            setting.set(false, cx);
        }
    });
    wait_for_marks(&mut app, &editor, 0);
}

#[gpui_kit::test]
fn leaves_alone_what_is_being_typed(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let editor = tab(&mut app, "");
    for part in ["delete ", "from ", "otters"] {
        app.input(part);
        app.pass(Duration::from_millis(100));
        assert!(marks(&mut app, &editor).is_empty());
    }
    let found = wait_for_marks(&mut app, &editor, 1);
    assert!(found[0].starts_with("delete"), "{found:?}");
    app.input(" where id = 1");
    wait_for_marks(&mut app, &editor, 0);
    // Parameters and unknown tables are no mistakes.
    app.input(";\nselect * from nothing where id = :id and name = ${name} and a = $1");
    settle(&mut app);
    assert!(marks(&mut app, &editor).is_empty());
}

#[gpui_kit::test]
fn finds_wrong_names_before_anything_has_run(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let schema = format!("assist_{}", Uuid::new_v4().simple());
    let (otters, rivers) = (format!("otters_{schema}"), format!("rivers_{schema}"));
    let sql = format!("select o.nme from {schema}.{otters} o;\nselect * from {schema}.{rivers}");
    let editor = tab(&mut app, &sql);
    let Some(id) = connect(&mut app) else { return };
    // Whoever made the schema wasn't us: the catalog is out of date.
    let make =
        format!("create schema {schema}; create table {schema}.{otters} (id int, name text)");
    behind_the_scenes(&mut app, id, &make);
    // It may have looked just before, when there was no such schema.
    app.update(|_, cx| {
        editor.update(cx, |this, cx| {
            this.forget_answers();
            this.check_again(cx);
        });
    });
    app.wait(|_, cx| {
        let mut problems = editor.read(cx).problems();
        problems.any(|one| one.message.contains("nme"))
    });

    let found = wait_for_marks(&mut app, &editor, 2);
    assert!(found[0].starts_with("nme:"), "{found:?}");
    assert!(found[1].contains(&rivers), "{found:?}");

    // The closest name is the first fix.
    put_cursor(&mut app, &editor, "select o.n".len());
    app.press("ctrl-.");
    settle(&mut app);
    app.press("enter");
    settle(&mut app);
    assert!(text(&mut app, &editor).starts_with("select o.name from"));
    wait_for_marks(&mut app, &editor, 1);

    // Somebody makes the other table, which nobody tells us. The next look
    // notices it, and says nothing wrong until then.
    let make = format!("create table {schema}.{rivers} (id int, river text)");
    behind_the_scenes(&mut app, id, &make);
    app.update(|_, cx| editor.update(cx, |this, _| this.forget_answers()));
    put_cursor(&mut app, &editor, 0);
    app.input(" ");
    wait_for_marks(&mut app, &editor, 0);
    behind_the_scenes(&mut app, id, &format!("drop schema {schema} cascade"));
}

#[gpui_kit::test]
fn knows_what_the_tab_has_made(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    if connect(&mut app).is_none() {
        return;
    }
    let schema = format!("assist_{}", Uuid::new_v4().simple());
    // Names of their own: while others change something with the same name,
    // nothing is said about it.
    let (table, temp) = (format!("t_{schema}"), format!("temp_{schema}"));
    let editor = tab(
        &mut app,
        &format!("select a, b from {schema}.{table}; select a, b from {temp}"),
    );
    // Neither is there yet.
    wait_for_marks(&mut app, &editor, 2);
    let run = |app: &mut TestApp, sql: &str| {
        app.update(|_, cx| editor.update(cx, |this, cx| this.run_sql(sql.to_owned(), cx)));
        app.wait(|_, cx| !editor.read(cx).is_running(cx));
        settle(app);
    };
    // Others don't see the first table until it is committed, and never the
    // second one.
    let make = format!(
        "create temp table {temp} (a int); begin; create schema {schema}; \
         create table {schema}.{table} (a int)"
    );
    run(&mut app, &make);
    assert!(marks(&mut app, &editor).is_empty());
    run(&mut app, "commit");
    let found = wait_for_marks(&mut app, &editor, 1);
    assert!(found[0].starts_with("b:"), "{found:?}");
    run(&mut app, &format!("drop schema {schema} cascade"));
    let found = wait_for_marks(&mut app, &editor, 1);
    assert!(found[0].contains(&schema), "{found:?}");
}

#[gpui_kit::test]
fn asks_the_server_if_allowed(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.update(|_, cx| problems::ASK_SERVER.set(true, cx));
    // Our parser doesn't know this and stays silent.
    let editor = tab(
        &mut app,
        "merge into a using b onn true when matched then do nothing",
    );
    settle(&mut app);
    assert!(marks(&mut app, &editor).is_empty());
    if connect(&mut app).is_none() {
        return;
    }
    let found = wait_for_marks(&mut app, &editor, 1);
    assert!(found[0].contains("syntax error"), "{found:?}");
}

#[gpui_kit::test]
fn goes_to_definitions_and_renames(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let editor = tab(
        &mut app,
        "select o.oid, o.relname from pg_class o where o.oid = 1",
    );
    if connect(&mut app).is_none() {
        return;
    }
    let cursor = |app: &mut TestApp| app.update(|_, cx| editor.read(cx).editor.read(cx).cursor());
    put_cursor(&mut app, &editor, 7);
    app.press("f12");
    settle(&mut app);
    assert_eq!(
        cursor(&mut app),
        "select o.oid, o.relname from pg_class ".len()
    );
    app.press("alt-down");
    settle(&mut app);
    assert_eq!(
        cursor(&mut app),
        "select o.oid, o.relname from pg_class o where ".len()
    );

    app.press("shift-f6");
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.input("c");
    app.press("enter");
    app.wait(|window, cx| !window.has_active_dialog(cx));
    assert_eq!(
        text(&mut app, &editor),
        "select c.oid, c.relname from pg_class c where c.oid = 1"
    );
    app.update(|_, _| ());
    settle(&mut app);

    // A table opens in a tab of its own.
    app.wait(|_, cx| {
        let catalogs = State::global(cx).catalogs.read(cx);
        let id = editor.read(cx).next_connection(cx).unwrap();
        let catalog = catalogs.catalog(id).unwrap();
        catalog
            .schema("pg_catalog")
            .is_some_and(|schema| schema.loaded)
    });
    put_cursor(&mut app, &editor, "select c.oid, c.relname from pg_c".len());
    app.press("f12");
    app.wait(|_, cx| shell::active::<ObjectTab>(cx).is_some());
}
