use gpui_kit::TestAppContext;
use otterbase_core::{ConnectionProfile, TransactionState, catalog::ObjectName, parse_url};
use otterbase_store::Store;

use super::{QueryEditor, What};
use crate::{features::query, shell, state::State, tests::TestApp};

/// Runs a script in a tab, then looks at what the app shows and knows.
fn works_like_postgres(variable: &str, cx: &mut TestAppContext) {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return;
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    let id = profile.id;
    let (connections, catalogs) = app.update(|_, cx| {
        let state = State::global(cx);
        (state.connections.clone(), state.catalogs.clone())
    });
    app.update(|_, cx| connections.update(cx, |connections, cx| connections.save(profile, cx)));

    // The first run comes before there is a connection, which must not make it
    // read this as the SQL of another database, with parameters in it.
    let sql = r"select '\':no parameter' as a # :either";
    let editor = app.update(|window, cx| query::open(sql, Some(id), window, cx));
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.run_part(What::Statement, cx)));
    app.wait(|_, cx| !editor.read(cx).is_busy(cx));
    app.update(|_, cx| {
        let outcome = editor.read(cx).outcome.read(cx);
        assert_eq!(outcome.titles().len(), 1, "{:?}", outcome.texts());
    });

    let sql = "drop database if exists otter_app; create database otter_app; use otter_app;\n\
               create table things (id int primary key, `the name` text);\n\
               insert into things values (1, 'é'), (2, null);\n\
               start transaction;\n\
               select 1; select * from things order by id; select nothing";
    let editor = app.update(|window, cx| query::open(sql, Some(id), window, cx));
    app.update(|_, cx| editor.update(cx, |editor, cx| editor.run_part(What::All, cx)));
    app.wait(|_, cx| !editor.read(cx).is_busy(cx));
    app.update(|_, cx| {
        let shown = editor.read(cx);
        let outcome = shown.outcome.read(cx);
        assert_eq!(outcome.titles(), ["select 1", "things"]);
        let said = outcome.texts();
        assert!(said.last().unwrap().contains("Unknown column"), "{said:?}");
        assert_eq!(shown.transaction, TransactionState::Open);
    });
    // `use` changes where completion looks.
    app.wait(|_, cx| editor.read(cx).completion_scope(cx).1.as_ref() == ["otter_app"]);

    let name = ObjectName::new("otter_app", "things");
    app.update(|_, cx| {
        catalogs.update(cx, |catalogs, cx| {
            catalogs.read(
                id,
                otterbase_core::catalog::Introspect::schema("otter_app"),
                cx,
            );
        });
    });
    app.wait(|_, cx| {
        let catalog = catalogs.read(cx).catalog(id);
        catalog.is_some_and(|catalog| catalog.relation(&name).is_some())
    });

    app.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            let state = editor.editor.clone();
            state.update(cx, |state, cx| {
                state.set_value("rollback; drop database otter_app", window, cx);
            });
            editor.run_part(What::All, cx);
        });
    });
    app.wait(|_, cx| !editor.read(cx).is_busy(cx));
    let active = app.update(|_, cx| shell::active::<QueryEditor>(cx));
    assert!(active.is_some());
}

#[gpui_kit::test]
fn mysql_works_like_postgres(cx: &mut TestAppContext) {
    works_like_postgres("OTTERBASE_TEST_MYSQL_URL", cx);
}

#[gpui_kit::test]
fn mariadb_works_like_postgres(cx: &mut TestAppContext) {
    works_like_postgres("OTTERBASE_TEST_MARIADB_URL", cx);
}
