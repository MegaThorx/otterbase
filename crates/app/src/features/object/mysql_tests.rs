use gpui_kit::TestAppContext;
use otterbase_core::{ConnectionProfile, Core, catalog::*, parse_url};
use otterbase_store::Store;

use super::{Content, ObjectTab, Page};
use crate::{
    features::object_tree::{self, ObjectTree},
    shell,
    state::State,
    tests::TestApp,
};

const SETUP: &str = "drop database if exists otter_objects; create database otter_objects;
    use otter_objects;
    create table things (id int primary key auto_increment, name varchar(20), key by_name (name))
        comment = 'Some things';
    create function same(a int) returns int deterministic return a;
    delimiter //
    create procedure same(a int) begin select a; select a; end//
    create event nightly on schedule every 1 day disable comment 'Cleans up' do
        begin delete from things; delete from things where id = 1; end//
    delimiter ;
    create view names as select name from things";

/// The tree, the overview, and the DDL, down to running that in an editor.
fn shows_every_kind(variable: &str, cx: &mut TestAppContext) {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return;
    };
    let core = Core::new().unwrap();
    let session = core.connect(&url).recv_blocking().unwrap().unwrap();
    let run = |sql: &str| {
        let query = session.execute(sql, 1);
        let events = query.events();
        while let Ok(event) = events.recv_blocking() {
            if let otterbase_core::QueryEvent::Failed(error) = event {
                panic!("{error}\n{sql}");
            }
        }
    };
    run(SETUP);
    let mut app = TestApp::start(Store::in_memory(), cx);
    let (params, credentials) = parse_url(&url).unwrap();
    let profile = ConnectionProfile::new(params);
    let id = profile.id;
    let secret = credentials.password.clone();
    assert!(secret.is_none(), "the servers for tests have no passwords");
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            connections.save(profile, cx);
            drop(connections.open(id, cx));
        });
    });

    let named = |kind, name: &str| ObjectRef::new(kind, ObjectName::new("otter_objects", name));
    let event = named(ObjectKind::Event, "nightly");
    let revealed = event.clone();
    app.update(|window, cx| object_tree::reveal(id, revealed, window, cx));
    app.wait(|_, cx| {
        let tree = shell::tool::<ObjectTree>(cx).unwrap();
        let selected = tree.read(cx).selected_node().cloned();
        matches!(selected, Some(crate::registry::TreeNode::Object { object, .. })
            if object == event)
    });

    let int = match session.server().version.contains("MariaDB") {
        true => "int(11)",
        false => "int",
    };
    let table = ObjectKind::Relation(RelationKind::Table);
    let view = ObjectKind::Relation(RelationKind::View);
    let routine = |kind| named(ObjectKind::Routine(kind), "same").with_detail(int);
    let mut scripts = Vec::new();
    for (object, overview, ddl) in [
        (
            named(table, "things"),
            "Some things",
            "COMMENT='Some things'",
        ),
        (
            named(view, "names"),
            "view",
            "VIEW `otter_objects`.`names` AS",
        ),
        (routine(RoutineKind::Function), "function", "RETURNS int"),
        (
            routine(RoutineKind::Procedure),
            "procedure",
            "select a; select a; end",
        ),
        (event.clone(), "every 1 day", "DISABLE\nCOMMENT 'Cleans up'"),
    ] {
        let tab = app.update(|window, cx| super::open(id, object.clone(), Page::Ddl, window, cx));
        app.wait(|_, cx| tab.read(cx).script.is_some());
        app.update(|_, cx| {
            let tab: &ObjectTab = tab.read(cx);
            assert!(matches!(tab.content, Content::Ready(_)));
            let lines = format!("{:?}", tab.pages);
            assert!(lines.contains(overview), "{lines}");
            let script = tab.script.clone().unwrap();
            assert!(script.contains(ddl), "{script}");
            scripts.push((object.clone(), script.to_string()));
        });
    }
    // What stands there can be run as it is.
    run("drop database otter_objects; create database otter_objects");
    scripts.iter().for_each(|(_, script)| run(script));
    for (object, script) in scripts {
        let tab = app.update(|window, cx| super::open(id, object, Page::Ddl, window, cx));
        app.update(|window, cx| tab.update(cx, |tab, cx| tab.read(window, cx)));
        app.wait(|_, cx| matches!(tab.read(cx).content, Content::Ready(_)));
        app.wait(|_, cx| tab.read(cx).script.is_some());
        app.update(|_, cx| assert_eq!(tab.read(cx).script.as_deref(), Some(script.as_str())));
    }
    run("drop database otter_objects");
}

#[gpui_kit::test]
fn objects_of_mysql(cx: &mut TestAppContext) {
    shows_every_kind("OTTERBASE_TEST_MYSQL_URL", cx);
}

#[gpui_kit::test]
fn objects_of_mariadb(cx: &mut TestAppContext) {
    shows_every_kind("OTTERBASE_TEST_MARIADB_URL", cx);
}
