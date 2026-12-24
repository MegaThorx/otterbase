//! Reads and compares whole databases.

use otterbase_core::{Connection, catalog::*, ddl::DdlWriter};

pub fn read(connection: &Connection, what: Introspect) -> Catalog {
    connection
        .introspect(what)
        .recv_blocking()
        .unwrap()
        .unwrap()
}

pub fn everything(connection: &Connection) -> Catalog {
    read(
        connection,
        Introspect {
            schemas: Schemas::User,
            server_objects: true,
            definitions: true,
            only: None,
            dependents: false,
            mentions: false,
        },
    )
}

pub fn writer(connection: &Connection) -> &'static dyn DdlWriter {
    connection.ddl().unwrap()
}

/// Leaves out what differs from one database to the next, whatever is in it.
pub fn comparable(catalog: &Catalog) -> Vec<Schema> {
    let schemas = catalog.schemas.iter().filter(|schema| !schema.system);
    schemas
        .map(|schema| {
            let mut schema = (**schema).clone();
            schema.id = 0;
            for relation in &mut schema.relations {
                relation.id = 0;
                relation.estimated_rows = None;
                for (ix, column) in relation.columns.iter_mut().enumerate() {
                    column.type_id = 0;
                    // A dropped column leaves a gap.
                    column.number = ix as i16;
                }
                relation.indexes.iter_mut().for_each(|index| index.id = 0);
            }
            schema
                .routines
                .iter_mut()
                .for_each(|routine| routine.id = 0);
            schema
                .sequences
                .iter_mut()
                .for_each(|sequence| sequence.id = 0);
            schema
                .types
                .iter_mut()
                .for_each(|data_type| data_type.id = 0);
            schema
        })
        .collect()
}

#[track_caller]
pub fn assert_same(source: &Catalog, target: &Catalog, script: &str) {
    let wrong = differences(source, target);
    assert!(wrong.is_empty(), "{}\n\nin\n{script}", wrong.join("\n"));
}

pub fn differences(source: &Catalog, target: &Catalog) -> Vec<String> {
    let (source_schemas, target_schemas) = (comparable(source), comparable(target));
    let names = |schemas: &[Schema]| -> Vec<String> {
        schemas.iter().map(|schema| schema.name.clone()).collect()
    };
    assert_eq!(names(&source_schemas), names(&target_schemas));
    let mut wrong = Vec::new();
    for (a, b) in source_schemas.iter().zip(&target_schemas) {
        compare(&mut wrong, &a.relations, &b.relations, |r| r.name.clone());
        compare(&mut wrong, &a.routines, &b.routines, |r| {
            format!("{}({})", r.name, r.signature)
        });
        compare(&mut wrong, &a.sequences, &b.sequences, |s| s.name.clone());
        compare(&mut wrong, &a.types, &b.types, |t| t.name.clone());
        let bare = |schema: &Schema| Schema {
            relations: Vec::new(),
            routines: Vec::new(),
            sequences: Vec::new(),
            types: Vec::new(),
            ..schema.clone()
        };
        compare(&mut wrong, &[bare(a)], &[bare(b)], |s| s.name.clone());
    }
    let (a, b) = (
        source.server.as_ref().unwrap(),
        target.server.as_ref().unwrap(),
    );
    compare(&mut wrong, &a.extensions, &b.extensions, |e| e.name.clone());
    compare(&mut wrong, &a.foreign_servers, &b.foreign_servers, |s| {
        s.name.clone()
    });
    compare(&mut wrong, &a.publications, &b.publications, |p| {
        p.name.clone()
    });
    wrong
}

fn compare<T: PartialEq + std::fmt::Debug>(
    wrong: &mut Vec<String>,
    a: &[T],
    b: &[T],
    name: impl Fn(&T) -> String,
) {
    for item in a {
        match b.iter().find(|other| name(other) == name(item)) {
            None => wrong.push(format!("{} is missing", name(item))),
            Some(other) if other != item => {
                let (left, right) = (format!("{item:#?}"), format!("{other:#?}"));
                let lines = left.lines().zip(right.lines());
                let lines = lines.filter(|(a, b)| a != b).take(4);
                let lines: Vec<_> = lines.map(|(a, b)| format!("  {a}\n  → {b}")).collect();
                wrong.push(format!("{} differs\n{}", name(item), lines.join("\n")));
            }
            Some(_) => {}
        }
    }
    for item in b {
        if !a.iter().any(|other| name(other) == name(item)) {
            wrong.push(format!("{} is new", name(item)));
        }
    }
}
