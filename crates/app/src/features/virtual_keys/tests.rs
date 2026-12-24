use gpui_kit::TestAppContext;
use otterbase_core::{ConnectionProfile, Core, catalog::ObjectName, parse_url};
use otterbase_store::Store;

use super::{Start, VirtualKeys, form::tests::guess, show};
use crate::{
    shell,
    state::{State, links},
    tests::{TestApp, connect_to},
};

/// Suggests keys, checks their rows, and guesses the rest of one.
fn finds_and_checks(variable: &str, cx: &mut TestAppContext) {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return;
    };
    let core = Core::new().unwrap();
    let session = core.connect(&url).recv_blocking().unwrap().unwrap();
    let schema = &*format!("virtual_keys_found_{}", std::process::id());
    let create = match url.starts_with("postgres") {
        true => format!(
            "drop schema if exists {schema} cascade; create schema {schema};
             set search_path = {schema};"
        ),
        false => {
            format!("drop database if exists {schema}; create database {schema}; use {schema};")
        }
    };
    let sql = format!(
        "{create}
         create table virtual_people (id int primary key);
         create table virtual_trips (id int primary key, virtual_person_id int);
         create table virtual_places (country int, city int, primary key (country, city));
         create table virtual_stops (id int primary key, country int, city int);
         insert into virtual_people values (1), (2);
         insert into virtual_trips values (1, 1), (2, 2), (3, null), (4, 9), (5, 8);"
    );
    let run = |sql: &str| {
        let query = session.execute(sql, 1);
        let events = query.events();
        while let Ok(event) = events.recv_blocking() {
            if let otterbase_core::QueryEvent::Failed(error) = event {
                panic!("{error}\n{sql}");
            }
        }
    };
    run(&sql);
    let mut app = TestApp::start(Store::in_memory(), cx);
    let id = connect_to(&mut app, ConnectionProfile::new(parse_url(&url).unwrap().0));
    app.update(|window, cx| show(id, window, cx));
    let of = |name: &str| ObjectName::new(schema, name);
    let find = |tab: &VirtualKeys| {
        let mut proposals = tab.proposals().iter();
        proposals
            .find(|proposal| proposal.key.table == of("virtual_trips"))
            .cloned()
    };
    app.wait(|_, cx| {
        let tab = shell::active::<VirtualKeys>(cx);
        tab.is_some_and(|tab| tab.read(cx).is_ready(cx) && find(tab.read(cx)).is_some())
    });
    let tab = app.update(|_, cx| shell::active::<VirtualKeys>(cx).unwrap());
    let found = app.update(|_, cx| find(tab.read(cx)).unwrap());
    assert!(found.is_likely);
    assert_eq!(found.key.references, of("virtual_people"));
    app.update(|_, cx| tab.update(cx, |tab, cx| tab.check([found.key.clone()], cx)));
    app.wait(|_, cx| tab.read(cx).found(&found.key).is_some());
    app.update(|_, cx| assert_eq!(tab.read(cx).found(&found.key), Some(&Ok(2))));
    app.update(|_, cx| super::add(id, vec![found.key.clone()], cx));
    app.wait(|_, cx| tab.read(cx).is_ready(cx) && find(tab.read(cx)).is_none());

    // Both columns of a key are filled in when only the tables are known.
    let start = Start {
        table: of("virtual_stops"),
        references: Some(of("virtual_places")),
        ..Start::default()
    };
    let key = app
        .update(|window, cx| guess(id, start.clone(), window, cx))
        .unwrap();
    assert_eq!(key.columns, ["country", "city"]);
    assert_eq!(key.referenced_columns, ["country", "city"]);
    // The same twice makes no sense.
    assert!(
        app.update(|window, cx| guess(id, start, window, cx))
            .is_none()
    );
    app.update(|_, cx| assert_eq!(links::keys(id, cx).len(), 2));

    // They can also be seen, and taken away, without a connection.
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.close(id, cx));
        super::remove(id, &key, cx);
        assert_eq!(links::keys(id, cx).len(), 1);
    });
    run(&match url.starts_with("postgres") {
        true => format!("drop schema {schema} cascade"),
        false => format!("drop database {schema}"),
    });
}

#[gpui_kit::test]
fn finds_and_checks_on_postgres(cx: &mut TestAppContext) {
    finds_and_checks("OTTERBASE_TEST_URL", cx);
}

#[gpui_kit::test]
fn finds_and_checks_on_mysql(cx: &mut TestAppContext) {
    finds_and_checks("OTTERBASE_TEST_MYSQL_URL", cx);
}

#[gpui_kit::test]
fn finds_and_checks_on_mariadb(cx: &mut TestAppContext) {
    finds_and_checks("OTTERBASE_TEST_MARIADB_URL", cx);
}
