//! Shapes from a real PostGIS. `scripts/test-postgis up` starts one and prints
//! what belongs in OTTERBASE_TEST_POSTGIS.

mod common;

use common::{block_on, fetch};
use otterbase_core::{
    Core, Session,
    geo::{Geometry, Kind, Place, to_degrees},
};

fn session() -> Option<(Core, Session)> {
    let Ok(url) = std::env::var("OTTERBASE_TEST_POSTGIS") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_POSTGIS is not set");
        return None;
    };
    let core = Core::new().unwrap();
    let session = core.connect(&url).recv_blocking().unwrap().unwrap();
    Some((core, session))
}

fn text(session: &Session, sql: &str) -> String {
    let rows = fetch(session, &format!("select {sql}")).unwrap();
    rows.iter().next().unwrap().string(0).unwrap()
}

#[test]
fn reads_every_kind_of_shape() {
    let Some((_core, session)) = session() else {
        return;
    };
    use Kind::{Collection, Line, Point, Polygon};
    // With the points, lines, and polygons that come out.
    let shapes = [
        ("POINT(1 2)", Point, [1, 0, 0]),
        ("POINT EMPTY", Point, [0, 0, 0]),
        ("POINT ZM (1 2 3 4)", Point, [1, 0, 0]),
        ("LINESTRING M (1 2 3, 4 5 6)", Line, [0, 1, 0]),
        (
            "POLYGON((0 0,9 0,9 9,0 0),(5 1,6 1,6 2,5 1))",
            Polygon,
            [0, 0, 1],
        ),
        ("POLYGON EMPTY", Polygon, [0, 0, 0]),
        ("MULTIPOINT Z (1 2 3, 4 5 6)", Point, [2, 0, 0]),
        ("MULTILINESTRING((0 0,1 1),(2 2,3 3))", Line, [0, 2, 0]),
        (
            "MULTIPOLYGON(((0 0,1 0,1 1,0 0)),((5 5,6 5,6 6,5 5)))",
            Polygon,
            [0, 0, 2],
        ),
        (
            "GEOMETRYCOLLECTION(POINT(1 1),GEOMETRYCOLLECTION(LINESTRING(0 0,1 1)))",
            Collection,
            [1, 1, 0],
        ),
        ("CIRCULARSTRING(0 0,1 1,2 0)", Line, [0, 1, 0]),
        (
            "COMPOUNDCURVE(CIRCULARSTRING(0 0,1 1,2 0),(2 0,3 0))",
            Line,
            [0, 1, 0],
        ),
        (
            "CURVEPOLYGON(COMPOUNDCURVE(CIRCULARSTRING(0 0,1 1,2 0),(2 0,0 0)))",
            Polygon,
            [0, 0, 1],
        ),
        (
            "MULTICURVE((0 0,5 5),CIRCULARSTRING(4 0,4 4,8 4))",
            Line,
            [0, 2, 0],
        ),
        (
            "MULTISURFACE(CURVEPOLYGON(CIRCULARSTRING(0 0,4 0,4 4,0 4,0 0)),((9 9,10 9,10 10,9 9)))",
            Polygon,
            [0, 0, 2],
        ),
        (
            "POLYHEDRALSURFACE Z (((0 0 0,0 1 0,1 1 0,0 0 0)))",
            Polygon,
            [0, 0, 1],
        ),
        ("TIN(((0 0,0 1,1 1,0 0)))", Polygon, [0, 0, 1]),
        ("TRIANGLE((0 0,0 1,1 1,0 0))", Polygon, [0, 0, 1]),
    ];
    for (shape, kind, counts) in shapes {
        for ndr in [
            "",
            "encode(st_asewkb({}, 'XDR'), 'hex')",
            "encode(st_asbinary({}), 'hex')",
        ] {
            let sql = match ndr {
                "" => format!("'{shape}'::geometry"),
                way => way.replace("{}", &format!("'{shape}'::geometry")),
            };
            let found = Geometry::read(&text(&session, &sql)).unwrap_or_else(|error| {
                panic!("{shape}: {error}");
            });
            let sizes = [found.points.len(), found.lines.len(), found.polygons.len()];
            assert_eq!((found.kind, sizes), (kind, counts), "{shape} {ndr}");
        }
    }
}

#[test]
fn the_server_transforms_the_rest() {
    let Some((_core, session)) = session() else {
        return;
    };
    // Austria's own grid, 2500 shapes, so that it takes several statements.
    let sql =
        "select st_transform(st_setsrid(st_makepoint(10 + n / 1000.0, 47), 4326), 31287)::text
        from generate_series(1, 2500) n union all select 'SRID=31287;POINT EMPTY'::geometry::text";
    let rows = fetch(&session, sql).unwrap();
    let texts: Vec<_> = rows.iter().map(|row| row.string(0).unwrap()).collect();
    assert_eq!(Geometry::read(&texts[0]).unwrap().srid, Some(31287));
    let found = block_on(to_degrees(&session, &texts)).unwrap();
    assert_eq!(found.len(), 2501);
    for (ix, shape) in found[..2500].iter().enumerate() {
        let shape = shape.as_ref().unwrap();
        assert_eq!(Place::of_srid(shape.srid), Some(Place::Degrees));
        let expected = 10. + (ix + 1) as f64 / 1000.;
        assert!((shape.points[0].x - expected).abs() < 1e-6);
        assert!((shape.points[0].y - 47.).abs() < 1e-6);
    }
    assert!(found[2500].as_ref().unwrap().is_empty());
    // Nobody knows this one.
    let unknown = text(&session, "st_setsrid(st_makepoint(1, 2), 990099)::text");
    assert!(block_on(to_degrees(&session, &[unknown])).is_err());
}

#[test]
fn projects_like_postgis() {
    let Some((_core, session)) = session() else {
        return;
    };
    for (x, y) in [(16.3725, 48.2083), (-179.9, -84.), (0., 0.), (151.2, -33.9)] {
        let degrees = format!("st_setsrid(st_makepoint({x}, {y}), 4326)");
        let meters = text(&session, &format!("st_transform({degrees}, 3857)::text"));
        let meters = Geometry::read(&meters).unwrap().at(Place::Meters).points[0];
        let degrees = Geometry::read(&text(&session, &degrees)).unwrap();
        let degrees = degrees.at(Place::Degrees).points[0];
        assert!((meters.x - degrees.x).abs() < 1e-9 && (meters.y - degrees.y).abs() < 1e-9);
    }
}
