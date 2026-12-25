//! Against the servers in OTTERBASE_TEST_URL and OTTERBASE_TEST_MYSQL_URL.
//! What came out of it is asked of the server, not of the page.

use gpui_kit::{Entity, TestAppContext, component::WindowExt as _};
use otterbase_core::{
    catalog::{Introspect, ObjectKind, ObjectName, ObjectRef, RelationKind, Schemas},
    compare::{IfThere, RowState, TablePair},
    transfer::Job,
};
use otterbase_store::Store;
use uuid::Uuid;

use super::{
    copy::{self, CopyPage},
    rows::{self, RowsPage},
    schemas::{self, SchemasPage},
    side::Chosen,
};
use crate::{
    features::transfer::run::{
        EntryState,
        testing::{execute, finish, outcome, start, start_on},
    },
    registry::Document as _,
    shell,
    state::State,
    tests::TestApp,
};

fn on(id: Uuid, schema: &str) -> Chosen {
    Chosen::on(id, Some(schema.to_owned()))
}

/// The schemas are newer than what the app knows.
fn refresh(app: &mut TestApp, ids: &[(Uuid, &str)]) {
    app.update(|_, cx| {
        let catalogs = State::global(cx).catalogs.clone();
        catalogs.update(cx, |catalogs, cx| {
            for (id, schema) in ids {
                let schemas = Schemas::Named(vec![(*schema).to_owned()]);
                let what = Introspect {
                    schemas,
                    ..Introspect::default()
                };
                catalogs.read(*id, what, cx);
            }
        });
    });
    let ids = ids.to_vec();
    app.wait(move |_, cx| {
        let catalogs = State::global(cx).catalogs.read(cx);
        ids.iter().all(|(id, schema)| {
            let catalog = catalogs.catalog(*id);
            catalog.is_some_and(|catalog| catalog.schema(schema).is_some_and(|s| s.loaded))
        })
    });
}

/// Fails if this isn't true.
#[track_caller]
fn check(app: &mut TestApp, id: Uuid, what: &str) {
    execute(
        app,
        id,
        &format!("select 1 / (case when {what} then 1 else 0 end)"),
    );
}

/// Says yes to the question that comes.
fn agree(app: &mut TestApp) {
    app.wait(|window, cx| window.has_active_dialog(cx));
    app.press("enter");
}

#[gpui_kit::test]
fn a_schema_becomes_like_another(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let old = "create table $schema.people (id int primary key, name text, city text, born date); \
               insert into $schema.people values (1, 'Ann', 'Graz', null); \
               create table $schema.extra (id int)";
    let Some((id, now)) = start(&mut app, old) else {
        return;
    };
    let new = "create table $schema.persons (id int primary key, name text, city text, born date, \
               mail text)";
    let (other, wanted) = start(&mut app, new).unwrap();
    refresh(&mut app, &[(id, &now), (other, &wanted)]);
    let page: Entity<SchemasPage> = app.update(|window, cx| {
        let kept = schemas::Kept::new(on(id, &now), on(other, &wanted));
        shell::open::<SchemasPage>(kept.saved(), window, cx)
    });
    app.update(|_, cx| page.update(cx, |page, cx| page.compare(cx)));
    app.wait(|_, cx| page.read(cx).is_written());
    app.update(|_, cx| {
        page.update(cx, |page, cx| {
            assert_eq!(page.suggested(), ["people"]);
            page.accept_first(cx);
        });
    });
    app.wait(|_, cx| page.read(cx).suggested().is_empty() && page.read(cx).is_written());
    app.update(|window, cx| page.update(cx, |page, cx| page.run(window, cx)));
    agree(&mut app);
    // Compared again after the script has run. What only this side has stays.
    let table = |name: &str| {
        let kind = ObjectKind::Relation(RelationKind::Table);
        ObjectRef::new(kind, ObjectName::new(&now, name))
    };
    let (persons, extra) = (table("persons"), table("extra"));
    app.wait(|_, cx| {
        let left = page.read(cx).left();
        left.iter().all(|object| object.name != persons.name) && left.contains(&extra)
    });
    check(
        &mut app,
        id,
        &format!("(select name from {now}.persons where mail is null) = 'Ann'"),
    );
    finish(&mut app, other, &wanted);
    finish(&mut app, id, &now);
}

#[gpui_kit::test]
fn a_script_that_stops_halfway_says_so(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let server = "OTTERBASE_TEST_MYSQL_URL";
    let old = "create table $schema.a (id int primary key); \
               create table $schema.b (id int primary key, size int); \
               insert into $schema.b values (1, 999)";
    let Some((id, now)) = start_on(server, &mut app, old) else {
        return;
    };
    let new = "create table $schema.a (id int primary key, name text); \
               create table $schema.b (id int primary key, size tinyint)";
    let (other, wanted) = start_on(server, &mut app, new).unwrap();
    refresh(&mut app, &[(id, &now), (other, &wanted)]);
    let page: Entity<SchemasPage> = app.update(|window, cx| {
        let kept = schemas::Kept::new(on(id, &now), on(other, &wanted));
        shell::open::<SchemasPage>(kept.saved(), window, cx)
    });
    app.update(|_, cx| page.update(cx, |page, cx| page.compare(cx)));
    app.wait(|_, cx| page.read(cx).is_written() && page.read(cx).left().len() == 2);
    app.update(|window, cx| page.update(cx, |page, cx| page.run(window, cx)));
    agree(&mut app);
    // Compared again, as one table is done, and still saying what went wrong.
    app.wait(|_, cx| page.read(cx).is_written() && page.read(cx).left().len() == 1);
    let failure = app.update(|_, cx| page.read(cx).failure(cx));
    let failure = failure.expect("a message");
    assert!(failure.contains("This is done and stays:"), "{failure}");
    finish(&mut app, other, &wanted);
    finish(&mut app, id, &now);
}

#[gpui_kit::test]
fn rows_become_like_others(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let table = "create table $schema.t (id int primary key, n numeric(9,3), note text); \
                 create table $schema.no_key (a int)";
    let old = format!(
        "{table}; insert into $schema.t values (1, 1.0, 'same'), (2, 2, 'old'), (3, 3, 'old'), \
         (4, 4, 'gone')"
    );
    let new = format!(
        "{table}; insert into $schema.t values (1, 1, 'same'), (2, 2, 'new'), (3, 3, 'new'), \
         (5, 5, 'added')"
    );
    let Some((id, now)) = start(&mut app, &old) else {
        return;
    };
    let (other, wanted) = start(&mut app, &new).unwrap();
    refresh(&mut app, &[(id, &now), (other, &wanted)]);
    let page: Entity<RowsPage> = app.update(|window, cx| {
        let kept = rows::Kept::new(on(id, &now), on(other, &wanted), Vec::new());
        shell::open::<RowsPage>(kept.saved(), window, cx)
    });
    app.wait(|_, cx| page.read(cx).names().len() == 2);
    app.update(|_, cx| page.update(cx, |page, cx| page.compare(None, cx)));
    app.wait(|_, cx| !page.read(cx).is_comparing());
    app.update(|_, cx| {
        let page = page.read(cx);
        assert_eq!(page.counts(), [1, 2, 1]);
        // One that can't be compared doesn't keep the others from it.
        let error = page.problem_of("no_key").unwrap();
        assert!(error.contains("key"), "{error}");
    });
    // Without the second of those that differ.
    app.update(|_, cx| {
        page.update(cx, |page, cx| {
            page.leave_out("t", RowState::Different, 1, cx);
            assert_eq!(page.counts(), [1, 1, 1]);
            page.run(cx);
        });
    });
    agree(&mut app);
    let done = outcome(&mut app);
    assert!(
        matches!(&done, EntryState::Done(text) if text.contains("1 added, 1 changed, 0 deleted")),
        "{done:?}"
    );
    check(
        &mut app,
        id,
        &format!(
            "(select string_agg(id || note, ',' order by id) from {now}.t) = \
             '1same,2new,3old,4gone,5added'"
        ),
    );
    app.wait(|_, cx| !page.read(cx).is_comparing() && page.read(cx).counts() == [0, 1, 1]);

    // A pair made by hand is there again after a restart, and so is what is
    // off.
    let pair = TablePair {
        key: vec!["a".into()],
        ..TablePair::new(
            ObjectName::new(&now, "no_key"),
            ObjectName::new(&wanted, "no_key"),
        )
    };
    let saved = app.update(|_, cx| {
        page.update(cx, |page, cx| {
            page.use_pair(pair.clone(), cx);
            page.switch_off("t", cx);
        });
        page.read(cx).save(cx)
    });
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            connections.close(id, cx);
            connections.close(other, cx);
        });
    });
    let page: Entity<RowsPage> =
        app.update(|window, cx| shell::open::<RowsPage>(saved, window, cx));
    // Nothing is known yet, so comparing connects first.
    app.update(|_, cx| page.update(cx, |page, cx| page.compare(None, cx)));
    app.wait(|_, cx| page.read(cx).names().len() == 2 && !page.read(cx).is_comparing());
    app.update(|_, cx| {
        let Some(Job::SyncRows(job)) = page.read(cx).job(false, cx).map(|(_, job)| job) else {
            panic!("there is no job");
        };
        assert_eq!(job.tables, [pair]);
        assert!(!job.choice.delete);
    });
    finish(&mut app, other, &wanted);
    finish(&mut app, id, &now);
}

#[gpui_kit::test]
fn a_schema_without_tables_says_so(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let Some((id, from)) = start(&mut app, "select 1") else {
        return;
    };
    let page: Entity<CopyPage> = app.update(|window, cx| {
        let kept = copy::Kept::new(on(id, &from), on(id, "public"), Vec::new());
        shell::open::<CopyPage>(kept.saved(), window, cx)
    });
    refresh(&mut app, &[(id, &from)]);
    app.wait(|_, cx| page.read(cx).nothing(cx) == "This schema has no tables.");
    finish(&mut app, id, &from);
}

#[gpui_kit::test]
fn tables_go_to_another_kind_of_server(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let sql = "create table $schema.a (id int primary key, flags boolean, tags text[], \
               note varchar(20)); insert into $schema.a values (1, true, '{x,y}', 'ä'), \
               (2, null, null, '')";
    let Some((id, from)) = start(&mut app, sql) else {
        return;
    };
    let Some((other, to)) = start_on("OTTERBASE_TEST_MYSQL_URL", &mut app, "select 1") else {
        return;
    };
    refresh(&mut app, &[(id, &from), (other, &to)]);
    let page: Entity<CopyPage> = app.update(|window, cx| {
        let table = ObjectName::new(&from, "a");
        let kept = copy::Kept::new(on(id, &from), on(other, &to), vec![table]);
        shell::open::<CopyPage>(kept.saved(), window, cx)
    });
    app.wait(|_, cx| {
        assert_eq!(page.read(cx).trouble(), None);
        page.read(cx).is_planned()
    });
    app.update(|_, cx| page.update(cx, |page, cx| page.copy(cx)));
    agree(&mut app);
    let done = outcome(&mut app);
    assert!(
        matches!(&done, EntryState::Done(text) if text.contains("2 rows")),
        "{done:?}"
    );
    execute(
        &mut app,
        other,
        &format!(
            "alter table {to}.a add constraint two check (id in (1, 2) and note in ('ä', ''))"
        ),
    );
    // It is there now, so the same again must not start.
    app.wait(|_, cx| page.read(cx).trouble().is_some());
    app.update(|_, cx| {
        page.update(cx, |page, cx| {
            assert!(!page.is_planned());
            page.if_there(IfThere::Append, cx);
        });
    });
    app.wait(|_, cx| page.read(cx).is_planned());
    // Rows with the same keys can't be added, and nothing else changes.
    app.update(|_, cx| page.update(cx, |page, cx| page.copy(cx)));
    agree(&mut app);
    let failed = outcome(&mut app);
    assert!(matches!(failed, EntryState::Failed(_)), "{failed:?}");
    finish(&mut app, other, &to);
    finish(&mut app, id, &from);
}
