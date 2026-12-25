use gpui_kit::{Entity, TestAppContext};
use otterbase_core::{ConnectionProfile, catalog::*, parse_url};
use otterbase_store::Store;

use super::{Content, Kept, ObjectTab, Page, overview::Line};
use crate::{
    state::State,
    tests::{self, TestApp},
};

const SETUP: &str = "create table dens (id integer primary key);
    create table otters (id integer primary key, den int references dens, name text);
    create table plain (a int);
    create view heavy as select id from otters";

#[test]
fn tabs_of_older_versions_still_open() {
    for (page, wanted) in [("ddl", Page::Ddl), ("overview", Page::Overview)] {
        let kept = format!(r#"{{"page": "{page}"}}"#);
        assert_eq!(serde_json::from_str::<Kept>(&kept).unwrap().page, wanted);
    }
}

/// Needs no server.
#[gpui_kit::test]
fn pages_are_there_if_they_show_something(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.db");
    std::fs::write(&path, "").unwrap();
    let mut app = TestApp::start(Store::in_memory(), cx);
    let params = parse_url(path.to_str().unwrap()).unwrap().0;
    let id = tests::connect_to(&mut app, ConnectionProfile::new(params));
    app.update(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        let open = connections.connection(id).unwrap().clone();
        let session = open.open_session().recv_blocking().unwrap().unwrap();
        gpui_kit::block_on(session.fetch(SETUP)).unwrap();
    });
    let open = |app: &mut TestApp, kind, name: &str, page| -> Entity<ObjectTab> {
        let object = ObjectRef::new(ObjectKind::Relation(kind), ObjectName::new("main", name));
        let tab = app.update(|window, cx| super::open(id, object, page, window, cx));
        app.wait(|_, cx| matches!(tab.read(cx).content, Content::Ready(_)));
        tab
    };
    let shown = |app: &mut TestApp, tab: &Entity<ObjectTab>| {
        let all = [Page::Overview, Page::Keys, Page::Privileges, Page::Ddl];
        app.update(|_, cx| {
            let tab = tab.read(cx);
            all.into_iter()
                .filter(|page| tab.has(*page))
                .collect::<Vec<_>>()
        })
    };

    let otters = open(&mut app, RelationKind::Table, "otters", Page::Overview);
    assert_eq!(
        shown(&mut app, &otters),
        [Page::Overview, Page::Keys, Page::Ddl]
    );
    app.click_label("Keys and indexes");
    app.update(|_, cx| {
        let tab = otters.read(cx);
        assert_eq!(tab.page(), Page::Keys);
        assert!(tab.lines().contains(&Line::Title("Foreign keys")));
    });
    app.click_label("Definition");
    app.wait(|_, cx| otters.read(cx).script.is_some());
    app.update(|_, cx| assert_eq!(otters.read(cx).page(), Page::Ddl));

    // What points at a table is said there.
    let dens = open(&mut app, RelationKind::Table, "dens", Page::Overview);
    app.update(|_, cx| {
        let lines = dens.read(cx).lines();
        assert!(
            lines.contains(&Line::Titles(None, Some("Is pointed to by"))),
            "{lines:?}"
        );
    });

    // A page without anything falls back to the first one.
    let heavy = open(&mut app, RelationKind::View, "heavy", Page::Keys);
    assert_eq!(shown(&mut app, &heavy), [Page::Overview, Page::Ddl]);
    app.update(|_, cx| assert_eq!(heavy.read(cx).page(), Page::Overview));
}
