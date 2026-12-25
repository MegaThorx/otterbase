//! The grid on MySQL and MariaDB, as far as they differ from Postgres.

use gpui_kit::TestAppContext;
use otterbase_core::data::{Condition, Filter, Operator};

use super::{
    CopyAs, GridView,
    tests::{Tester, start_on},
};
use crate::state::State;

const THINGS: &str = "create table t (id int auto_increment primary key, name varchar(9) not null,
        size decimal(6,2) default 1.5, twice decimal(8,2) as (size * 2) stored,
        kind enum('one', 'two'), data blob);
    insert into t (name, kind, data) values ('a', 'one', 0x00ff), ('b', null, null), ('c', 'two', '');";

const NAMES: &str = "create table t (id int primary key, name varchar(9), key (name));
        insert into t values (1, 'b'), (2, 'A_x'), (3, 'Abx'), (4, null)";
const KEYLESS: &str =
    "create table t (id int primary key, name varchar(9)); insert into t values (1, 'a');
        create table keyless (name varchar(9)); insert into keyless values ('a'), ('a')";
const NUMBERS: &str =
    "create table t (id int primary key, n int); insert into t values (1, 1), (2, 2)";

/// One test for each server, as an app needs its test to itself.
macro_rules! on_both {
    ($($mysql:ident, $mariadb:ident: $test:ident($schema:literal, $sql:expr);)*) => {$(
        #[gpui_kit::test]
        fn $mysql(cx: &mut TestAppContext) {
            start_on("OTTERBASE_TEST_MYSQL_URL", $schema, $sql, cx).map($test);
        }

        #[gpui_kit::test]
        fn $mariadb(cx: &mut TestAppContext) {
            start_on("OTTERBASE_TEST_MARIADB_URL", $schema, $sql, cx).map($test);
        }
    )*};
}

on_both! {
    tables_on_mysql, tables_on_mariadb: tables_are_changed_and_saved("grid_mysql_table", THINGS);
    filters_on_mysql, filters_on_mariadb: the_server_filters_and_sorts("grid_mysql_filter", NAMES);
    results_on_mysql, results_on_mariadb:
        results_are_changed_where_they_can_be("grid_mysql_query", KEYLESS);
    bytes_on_mysql, bytes_on_mariadb: files_go_into_cells("grid_mysql_bytes", THINGS);
    lost_on_mysql, lost_on_mariadb: changed_rows_survive_a_reconnect("grid_mysql_lost", NUMBERS);
}

fn tables_are_changed_and_saved(mut t: Tester) {
    t.open_table("t");
    assert_eq!(
        t.cells(),
        [
            "1|a|1.50|3.00|one|0x00FF",
            "2|b|1.50|3.00|∅|∅",
            "3|c|1.50|3.00|two|0x"
        ]
    );
    t.set(0, 3, "9");
    assert!(t.status().contains("computes"), "{}", t.status());
    t.set(0, 2, "7");
    t.set(1, 5, "0x41");
    t.select(2, 1);
    t.act(|view, _, cx| view.delete_rows(cx));
    t.select(0, 1);
    t.act(GridView::duplicate_rows);
    t.idle();
    t.save();
    assert_eq!(t.problem(), "");
    // The server gave the new row its number.
    assert_eq!(
        t.cells(),
        [
            "4|a|7.00|14.00|one|0x00FF",
            "1|a|7.00|14.00|one|0x00FF",
            "2|b|1.50|3.00|∅|0x41"
        ]
    );

    // Somebody else was faster.
    t.set(1, 1, "mine");
    t.sql("update t set name = 'A' where id = 1");
    t.save();
    assert_eq!(t.act(|view, _, _| view.conflicts.len()), 1);
    t.act(|view, _, cx| view.resolve(true, cx));
    t.save();
    assert_eq!(
        t.sql("select name from t where id = 1"),
        [Some("mine".into())]
    );

    t.set(1, 1, "much too long");
    t.save();
    assert!(t.problem().contains("too long"), "{}", t.problem());
    t.act(|view, _, cx| view.discard(cx));

    t.act(|view, _, cx| view.change_grid(cx, |grid| grid.selection.select_all()));
    let copied = t.copy_as(CopyAs::Insert, true);
    assert_eq!(
        copied.lines().next(),
        Some("insert into `grid_mysql_table`.`t` (`id`, `name`, `size`, `kind`, `data`) values")
    );
    assert!(
        copied.contains("(1, 'mine', 7.00, 'one', x'00FF')"),
        "{copied}"
    );
}

fn files_go_into_cells(mut t: Tester) {
    t.open_table("t");
    t.select(0, 5);
    t.app.press("f3");
    let panel = t.act(|view, _, _| view.panel.clone());
    t.app
        .wait(|_, cx| panel.read(cx).bytes() == Some(&[0, 0xff]));
    // The same runs on MariaDB at the same time.
    let name = format!("otterbase-{}.bin", uuid::Uuid::new_v4());
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, [b'\\', b'x', 0, 0xfe]).unwrap();
    t.app
        .update(|_, cx| panel.update(cx, |panel, cx| panel.load(path.clone(), cx)));
    t.app
        .wait(|_, cx| panel.read(cx).bytes() == Some(b"\\x\0\xfe"));
    std::fs::remove_file(path).unwrap();
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select hex(data) from t where id = 1"),
        [Some("5C7800FE".into())]
    );
}

fn the_server_filters_and_sorts(mut t: Tester) {
    t.open_table("t");
    t.act(|view, window, cx| view.sort_by(1, Some(false), false, window, cx));
    t.follow_table();
    assert_eq!(t.cells(), ["4|∅", "2|A_x", "3|Abx", "1|b"]);
    let filter = Filter {
        conditions: vec![Condition::new("name", Operator::Contains, "a_")],
        ..Filter::default()
    };
    t.act(|view, window, cx| view.apply_filter(filter, window, cx).unwrap());
    t.follow_table();
    assert_eq!(t.cells(), ["2|A_x"]);
}

fn results_are_changed_where_they_can_be(mut t: Tester) {
    t.query("select upper(name) loud, name, id from $.t");
    t.set(0, 0, "x");
    assert_eq!(t.status(), "This column was computed by the query.");
    t.set(0, 1, "b");
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(t.cells(), ["A|b|1"]);
    let why = |t: &mut Tester| t.act(|view, _, cx| view.why_fixed(cx).unwrap_or_default());
    t.query("select name from $.t");
    assert!(why(&mut t).contains("key"), "{}", why(&mut t));
    t.query("select a.id, a.name from $.t a, $.t b");
    assert!(why(&mut t).contains("more than once"), "{}", why(&mut t));
    t.query("select a.id, a.name from $.t a /*! join $.t b */");
    assert!(why(&mut t).contains("more than once"), "{}", why(&mut t));
    t.open_table("keyless");
    assert_eq!(t.cells(), ["a", "a"]);
    assert!(why(&mut t).contains("no primary key"), "{}", why(&mut t));
}

fn changed_rows_survive_a_reconnect(mut t: Tester) {
    t.open_table("t");
    t.set(1, 1, "-2");
    let id = t.connection;
    let lost = t.app.update(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        connections.connection(id).unwrap().clone()
    });
    let query = lost.metadata().execute("kill connection_id()", 1);
    t.app.wait(|_, _| lost.metadata().is_closed());
    drop(query);
    t.app.wait(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        let open = connections.connection(id);
        open.is_some_and(|open| !open.metadata().is_closed())
    });
    assert_eq!(t.cells(), ["1|1", "2|-2"]);
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(t.sql("select n from t where id = 2"), [Some("-2".into())]);
}
