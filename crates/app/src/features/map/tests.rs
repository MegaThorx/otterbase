//! Maps in a window without a screen, on real servers.

use gpui_kit::{Entity, TestAppContext};
use otterbase_core::{
    ConnectionProfile, Core,
    catalog::ObjectName,
    data::{Condition, Filter, Operator},
    geo::Place,
    parse_url,
};
use otterbase_store::Store;
use uuid::Uuid;

use super::{document::MapDocument, load};
use crate::{
    features::{
        query::{self, QueryEditor},
        table_data,
    },
    registry::commands,
    shell,
    tests::{TestApp, connect_to},
    ui::grid::GridView,
};

/// An app with a connection to a server on which these statements were run.
fn start(variable: &str, sql: &[&str], cx: &mut TestAppContext) -> Option<(TestApp, Uuid)> {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return None;
    };
    let core = Core::new().unwrap();
    let session = core.connect(&url).recv_blocking().unwrap().unwrap();
    for sql in sql {
        futures_lite::future::block_on(session.fetch(sql)).unwrap();
    }
    let mut app = TestApp::start(Store::in_memory(), cx);
    let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    let id = connect_to(&mut app, profile);
    Some((app, id))
}

fn run(app: &mut TestApp, id: Uuid, sql: &str) -> Entity<GridView> {
    let editor = app.update(|window, cx| {
        let editor = query::open(sql, Some(id), window, cx);
        editor.update(cx, QueryEditor::run);
        editor
    });
    let running = editor.clone();
    app.wait(move |_, cx| {
        let editor = running.read(cx);
        let grid = editor.results.read(cx).grid.read(cx);
        // Only then the types of extensions have their names.
        !editor.is_busy(cx) && grid.snapshot(cx).rows() > 0 && grid.is_resolved()
    });
    app.update(|_, cx| editor.read(cx).results.read(cx).grid.clone())
}

fn filter(app: &mut TestApp, grid: &Entity<GridView>, id: &str) {
    let filter = Filter {
        conditions: vec![Condition {
            column: "id".into(),
            operator: Operator::Is,
            value: id.into(),
        }],
        ..Filter::default()
    };
    app.update(|window, cx| {
        let set = grid.update(cx, |grid, cx| grid.apply_filter(filter, window, cx));
        set.unwrap();
    });
}

fn map(app: &mut TestApp) -> Entity<MapDocument> {
    app.update(|window, cx| commands::run("map.open", window, cx));
    app.wait(|_, cx| {
        let map = shell::active::<MapDocument>(cx);
        map.is_some_and(|map| map.read(cx).is_ready())
    });
    app.update(|_, cx| shell::active::<MapDocument>(cx).unwrap())
}

#[gpui_kit::test]
fn shapes_and_rows_are_selected_together(cx: &mut TestAppContext) {
    let Some((mut app, id)) = start("OTTERBASE_TEST_POSTGIS", &[], cx) else {
        return;
    };
    // The last one is in Austria's own grid, and one has no place.
    let grid = run(
        &mut app,
        id,
        "select *, id > 2 as late from (values
            (1, 'a', st_setsrid(st_makepoint(10, 47), 4326)),
            (2, 'b', st_transform(st_setsrid(st_makepoint(14, 48), 4326), 3857)),
            (3, 'a', null),
            (4, 'b', st_transform(st_setsrid(st_makepoint(16, 46), 4326), 31287))
        ) v(id, kind, shape)",
    );
    let map = map(&mut app);
    app.update(|_, cx| {
        let map = map.read(cx);
        let shapes = map.shapes();
        assert_eq!(shapes.place, Place::Degrees);
        assert!(shapes.notes.is_empty(), "{:?}", shapes.notes);
        let at = |ix: usize| {
            let place = shapes.shapes[ix].as_ref().unwrap().points[0];
            let place = Place::Degrees.back(place);
            (place.x.round(), place.y.round())
        };
        assert_eq!((at(0), at(1), at(3)), ((10., 47.), (14., 48.), (16., 46.)));
        assert!(shapes.shapes[2].is_none());
    });
    app.update(|_, cx| map.update(cx, |map, cx| map.click_on(3, false, cx)));
    let rows = |app: &mut TestApp| {
        let rows = app.update(|_, cx| {
            let grid = grid.read(cx);
            let model = grid.snapshot(cx);
            let rows = grid.selected_rows(cx).into_iter();
            rows.map(|row| model.cell(row, 0).text().unwrap().to_owned())
                .collect::<Vec<_>>()
        });
        rows.join(",")
    };
    assert_eq!(rows(&mut app), "4");
    app.update(|_, cx| map.update(cx, |map, cx| map.click_on(0, true, cx)));
    assert_eq!(rows(&mut app), "1,4");
    // And back.
    app.update(|_, cx| grid.update(cx, |grid, cx| grid.select_cell(1, 0, cx)));
    app.wait(|_, cx| map.read(cx).selected() == [1]);
    app.update(|_, cx| map.update(cx, |map, cx| map.color_by("kind", cx)));
    app.wait(|_, cx| map.read(cx).is_ready());
    app.update(|_, cx| {
        let colors = map.read(cx).colors();
        assert_eq!(
            (&colors.of[..], &colors.labels[..]),
            (&[0, 1, 0, 1][..], &["a".into(), "b".into()][..])
        );
    });
    // As the grid writes them.
    app.update(|_, cx| map.update(cx, |map, cx| map.color_by("late", cx)));
    app.wait(|_, cx| map.read(cx).colors().labels == ["false", "true"]);
    filter(&mut app, &grid, "2");
    app.wait(|_, cx| {
        let map = map.read(cx);
        map.is_ready() && map.shapes().shapes.iter().flatten().count() == 1
    });
}

#[gpui_kit::test]
fn a_map_shows_the_rows_of_the_next_run(cx: &mut TestAppContext) {
    let Some((mut app, id)) = start("OTTERBASE_TEST_POSTGIS", &[], cx) else {
        return;
    };
    let points = |count| {
        format!("select st_setsrid(st_makepoint(n, 2), 4326) s from generate_series(1, {count}) n")
    };
    let editor = app.update(|window, cx| {
        let editor = query::open(&points(3), Some(id), window, cx);
        editor.update(cx, QueryEditor::run);
        editor
    });
    app.wait(|_, cx| {
        let grid = editor.read(cx).results.read(cx).grid.read(cx);
        grid.snapshot(cx).rows() == 3 && grid.is_resolved()
    });
    let map = map(&mut app);
    let count = |map: &MapDocument| map.has_shapes().then(|| map.shapes().shapes.len());
    for (sql, expected) in [
        (points(5), Some(5)),
        ("select 1 as a".into(), None),
        (points(7), Some(7)),
        (points(9).replace("4326)", "4326)::geography"), Some(9)),
    ] {
        app.update(|window, cx| {
            shell::show(&editor, window, cx);
            editor.update(cx, |editor, cx| {
                let text = editor.editor.clone();
                text.update(cx, |text, cx| text.set_value(sql.clone(), window, cx));
                editor.run(cx);
            });
        });
        app.wait(|_, cx| {
            let map = map.read(cx);
            count(map) == expected && (expected.is_none() || map.is_ready())
        });
    }
}

#[gpui_kit::test]
fn long_shapes_of_a_table_are_whole(cx: &mut TestAppContext) {
    let sql = [
        "drop schema if exists jobs_map cascade",
        "create schema jobs_map",
        "create table jobs_map.t (id int primary key, shape geometry(polygon, 4326))",
        // About a thousand points each, far more than a table shows.
        "insert into jobs_map.t select n,
            st_buffer(st_setsrid(st_makepoint(n % 20, n / 20), 4326), 0.4, 250)
            from generate_series(1, 120) n",
    ];
    let Some((mut app, id)) = start("OTTERBASE_TEST_POSTGIS", &sql, cx) else {
        return;
    };
    let table = app.update(|window, cx| {
        let name = ObjectName::new("jobs_map", "t");
        table_data::open(id, name, Filter::default(), window, cx)
    });
    app.wait(|_, cx| {
        let grid = table.read(cx).results.read(cx).grid.read(cx);
        grid.snapshot(cx).rows() == 120 && grid.is_resolved()
    });
    let map = map(&mut app);
    app.update(|_, cx| {
        let shapes = map.read(cx).shapes();
        assert!(shapes.notes.is_empty(), "{:?}", shapes.notes);
        let sizes = shapes
            .shapes
            .iter()
            .map(|shape| shape.as_ref().unwrap().size());
        assert!(sizes.min().unwrap() > 900);
    });
    // In another order, a row still belongs to its own shape.
    let grid = app.update(|_, cx| table.read(cx).results.read(cx).grid.clone());
    app.update(|window, cx| {
        grid.update(cx, |grid, cx| {
            grid.sort_by(0, Some(true), false, window, cx);
        });
    });
    app.wait(|_, cx| {
        let now = grid.read(cx).snapshot(cx);
        let map = map.read(cx);
        let is_sorted = now.rows() == 120
            && now
                .row_id(0)
                .is_some_and(|row| now.cell(row, 0).text() == Some("120"));
        is_sorted && map.is_ready() && map.shapes().model.is_same(&now)
    });
    app.update(|_, cx| grid.update(cx, |grid, cx| grid.select_cell(0, 0, cx)));
    app.wait(|_, cx| map.read(cx).selected() == [0]);
    // What the server leaves out is gone from the map, too.
    filter(&mut app, &grid, "7");
    app.wait(|_, cx| {
        let map = map.read(cx);
        map.is_ready() && map.shapes().shapes.len() == 1
    });
    // Another look at the same rows is no other map.
    let again = app.update(|window, cx| {
        let tables = shell::all::<table_data::TableData>(cx);
        shell::show(&tables[0], window, cx);
        shell::all::<MapDocument>(cx).len()
    });
    assert_eq!(again, 1);
}

#[gpui_kit::test]
fn unknown_places_get_a_grid(cx: &mut TestAppContext) {
    let Some((mut app, id)) = start("OTTERBASE_TEST_POSTGIS", &[], cx) else {
        return;
    };
    run(
        &mut app,
        id,
        "select st_setsrid(st_makepoint(n * 1000, 2), 990099) as shape from generate_series(1, 3) n",
    );
    let map = map(&mut app);
    app.update(|_, cx| {
        let shapes = map.read(cx).shapes();
        assert_eq!(shapes.place, Place::Plain);
        assert!(shapes.notes[0].contains("990099"), "{:?}", shapes.notes);
        assert_eq!(shapes.shapes.iter().flatten().count(), 3);
        assert!(!shapes.could_be_degrees);
    });
}

fn mysql_shapes(variable: &str, cx: &mut TestAppContext) {
    let sql = [
        "drop database if exists jobs_map",
        "create database jobs_map",
        "create table jobs_map.t (id int primary key, spot point, area polygon)",
        "insert into jobs_map.t values (1, st_geomfromtext('POINT(1 2)'), null)",
    ];
    let Some((mut app, id)) = start(variable, &sql, cx) else {
        return;
    };
    run(
        &mut app,
        id,
        "select 1 as id, st_geomfromtext('POLYGON((0 0,4 0,4 4,0 4,0 0))') as shape
         union all select 2, st_geomfromtext('POINT(1 2)')",
    );
    let map = map(&mut app);
    app.update(|_, cx| {
        let shapes = map.read(cx).shapes();
        assert_eq!(
            (shapes.place, shapes.could_be_degrees),
            (Place::Plain, true)
        );
        assert_eq!(shapes.shapes.iter().flatten().count(), 2);
    });
    // Tables say more about their columns than the results of queries.
    let table = app.update(|window, cx| {
        let name = ObjectName::new("jobs_map", "t");
        table_data::open(id, name, Filter::default(), window, cx)
    });
    app.wait(|_, cx| {
        let grid = table.read(cx).results.read(cx).grid.read(cx);
        load::columns(&grid.snapshot(cx)) == [1, 2]
    });
}

#[gpui_kit::test]
fn shapes_of_mysql(cx: &mut TestAppContext) {
    mysql_shapes("OTTERBASE_TEST_MYSQL_URL", cx);
}

#[gpui_kit::test]
fn shapes_of_mariadb(cx: &mut TestAppContext) {
    mysql_shapes("OTTERBASE_TEST_MARIADB_URL", cx);
}
