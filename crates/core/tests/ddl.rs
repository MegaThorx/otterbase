//! Creates all kinds of objects, writes their DDL, runs that in an empty
//! database, and compares the two catalogs.
//!
//! With OTTERBASE_DDL_KEEP set to a directory, the scripts are written there
//! and the databases stay, to compare them with other tools.

mod common;

use std::sync::Arc;

use common::{open_url, own_servers, run};
use otterbase_core::{
    Connection, Core, Session,
    catalog::*,
    ddl::{DdlWriter, Options, Script},
};

const SOURCE: &str = "otterbase_ddl_source";
const TARGET: &str = "otterbase_ddl_target";

const FIXTURE: &str = include_str!("fixtures/ddl.sql");
/// What only newer servers understand, by the first version that does.
const NEWER: [(u32, &str); 3] = [
    (15, include_str!("fixtures/ddl_15.sql")),
    (17, include_str!("fixtures/ddl_17.sql")),
    (18, include_str!("fixtures/ddl_18.sql")),
];

struct Databases {
    url: String,
    core: Core,
    admin: Connection,
    major: u32,
}

impl Databases {
    fn create(url: String) -> Self {
        let (core, admin) = open_url(&url, |_| {});
        let major = admin.server().major;
        let databases = Self {
            url,
            core,
            admin,
            major,
        };
        databases.drop();
        databases
            .admin("create role otterbase_ddl_reader; create role \"Otterbase ddl Owner\" login;");
        for name in [SOURCE, TARGET] {
            databases.admin(&format!("create database {name} template template0"));
        }
        databases
    }

    fn admin(&self, sql: &str) {
        run(self.admin.metadata(), sql);
    }

    fn drop(&self) {
        for name in [SOURCE, TARGET] {
            self.admin(&format!("drop database if exists {name} with (force)"));
        }
        self.admin("drop role if exists otterbase_ddl_reader, \"Otterbase ddl Owner\"");
    }

    fn open(&self, database: &str) -> (Connection, Session) {
        let mut profile = self.admin.profile().clone();
        profile.params.database = database.to_owned();
        let (_, credentials) = otterbase_core::parse_url(&self.url).unwrap();
        let connection = self.core.open(&profile, credentials);
        let connection = connection.recv_blocking().unwrap().unwrap();
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        (connection, session)
    }
}

fn read(connection: &Connection, what: Introspect) -> Catalog {
    connection
        .introspect(what)
        .recv_blocking()
        .unwrap()
        .unwrap()
}

fn everything(connection: &Connection) -> Catalog {
    read(
        connection,
        Introspect {
            schemas: Schemas::User,
            server_objects: true,
            definitions: true,
            only: None,
        },
    )
}

fn writer(connection: &Connection) -> &'static dyn DdlWriter {
    connection.dialect().ddl().unwrap()
}

/// Leaves out what differs from one database to the next, whatever is in it.
fn comparable(catalog: &Catalog) -> Vec<Schema> {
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
fn assert_same(source: &Catalog, target: &Catalog, script: &str) {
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
    assert!(wrong.is_empty(), "{}\n\nin\n{script}", wrong.join("\n"));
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

/// Runs each statement by itself, to say which one fails.
fn play(session: &Session, script: &Script) {
    run(session, "set check_function_bodies = off");
    for step in &script.steps {
        if let Err(error) = common::fetch(session, &step.sql) {
            panic!("{error}\n{}\n\nin\n{script}", step.sql);
        }
    }
}

#[test]
fn a_database_can_be_made_again() {
    for url in own_servers() {
        make_again(Databases::create(url));
    }
}

fn make_again(databases: Databases) {
    eprintln!("PostgreSQL {}", databases.major);
    let (source, session) = databases.open(SOURCE);
    let newer = NEWER.iter().filter(|(major, _)| *major <= databases.major);
    for sql in std::iter::once(FIXTURE).chain(newer.map(|(_, sql)| *sql)) {
        for statement in source.dialect().split(sql) {
            run(&session, &sql[statement.range.clone()]);
        }
    }
    let ddl = writer(&source);
    let before = everything(&source);
    let script = ddl.create_all(&before, Options::default());
    let (target, session) = databases.open(TARGET);
    assert!(!script.to_string().contains("range_constructor"));
    let keep = std::env::var("OTTERBASE_DDL_KEEP").ok();
    if let Some(directory) = &keep {
        let file = format!("{directory}/ddl_{}.sql", databases.major);
        std::fs::write(file, script.to_string()).unwrap();
    }
    play(&session, &script);
    let after = everything(&target);
    assert_same(&before, &after, &script.to_string());
    let again = ddl.create_all(&after, Options::default());
    assert_eq!(script.to_string(), again.to_string());

    // Written as one text it works as well, since the pieces are told apart
    // by the same rules that split what the user writes.
    let statements = source.dialect().split(&script.to_string()).len();
    assert_eq!(statements, script.steps.len());

    one_by_one(&source, &before);
    if keep.is_none() {
        databases.drop();
    }
}

/// The DDL of a single object reads only that object, and says the same as
/// the whole catalog does.
fn one_by_one(connection: &Connection, catalog: &Catalog) {
    let ddl = writer(connection);
    for schema in catalog.schemas.iter().filter(|schema| !schema.system) {
        for object in objects(schema) {
            let small = read(connection, Introspect::object(&object));
            let from_small = ddl.create(&small, &object, Options::default());
            let from_small = from_small.unwrap_or_else(|| panic!("no DDL for {object:?}"));
            let from_all = ddl.create(catalog, &object, Options::default()).unwrap();
            assert!(!from_small.is_empty(), "{object:?}");
            assert_eq!(from_small.to_string(), from_all.to_string(), "{object:?}");
        }
    }
}

fn objects(schema: &Arc<Schema>) -> Vec<ObjectRef> {
    let name = |name: &str| ObjectName::new(schema.name.clone(), name);
    let mut objects = Vec::new();
    for relation in &schema.relations {
        let table = name(&relation.name);
        objects.push(ObjectRef::new(
            ObjectKind::Relation(relation.kind),
            table.clone(),
        ));
        let mut part = |kind, detail: &str| {
            objects.push(ObjectRef::new(kind, table.clone()).with_detail(detail));
        };
        relation
            .columns
            .iter()
            .for_each(|c| part(ObjectKind::Column, &c.name));
        relation
            .constraints
            .iter()
            .for_each(|c| part(ObjectKind::Constraint, &c.name));
        relation
            .foreign_keys
            .iter()
            .for_each(|k| part(ObjectKind::ForeignKey, &k.name));
        relation
            .indexes
            .iter()
            .for_each(|i| part(ObjectKind::Index, &i.name));
        relation
            .policies
            .iter()
            .for_each(|p| part(ObjectKind::Policy, &p.name));
        relation
            .rules
            .iter()
            .for_each(|r| part(ObjectKind::Rule, &r.name));
        let triggers = relation
            .triggers
            .iter()
            .filter(|trigger| !trigger.inherited);
        triggers.for_each(|t| part(ObjectKind::Trigger, &t.name));
    }
    let routines = schema.routines.iter();
    for routine in routines.filter(|routine| routine.extension.is_none()) {
        let object = ObjectRef::new(ObjectKind::Routine(routine.kind), name(&routine.name));
        objects.push(object.with_detail(routine.signature.clone()));
    }
    for data_type in &schema.types {
        objects.push(ObjectRef::new(
            ObjectKind::Type(data_type.kind),
            name(&data_type.name),
        ));
    }
    let sequences = schema
        .sequences
        .iter()
        .filter(|sequence| sequence.owned_by.is_none());
    objects.extend(sequences.map(|s| ObjectRef::new(ObjectKind::Sequence, name(&s.name))));
    objects
}

#[test]
fn roles_and_databases_can_be_made_again() {
    for url in own_servers() {
        make_roles_and_databases_again(&url);
    }
}

fn make_roles_and_databases_again(url: &str) {
    let (_core, connection) = open_url(url, |_| {});
    let session = connection.metadata();
    let clean = "drop database if exists otterbase_ddl_shop;
        drop role if exists otterbase_ddl_clerk, \"Otterbase ddl Boss\"";
    run(session, clean);
    run(
        session,
        "create role \"Otterbase ddl Boss\" superuser createdb createrole bypassrls replication
           noinherit login connection limit 3 valid until '2040-01-01 00:00:00+00';
         create role otterbase_ddl_clerk;
         comment on role otterbase_ddl_clerk is 'It''s for clerks';
         grant otterbase_ddl_clerk to \"Otterbase ddl Boss\" with admin option;
         alter role \"Otterbase ddl Boss\" set search_path = \"$user\", 'Shop''s';
         alter role \"Otterbase ddl Boss\" set work_mem = '64MB';
         create database otterbase_ddl_shop template template0 encoding 'UTF8'
           lc_collate 'C' lc_ctype 'C' owner otterbase_ddl_clerk connection limit 7;
         comment on database otterbase_ddl_shop is 'Shop';
         alter database otterbase_ddl_shop set statement_timeout = '5s';
         revoke connect on database otterbase_ddl_shop from public;
         grant connect on database otterbase_ddl_shop to \"Otterbase ddl Boss\";",
    );
    let what = || Introspect {
        server_objects: true,
        ..Introspect::default()
    };
    let before = read(&connection, what());
    let objects = [
        ObjectRef::server(ObjectKind::Role, "otterbase_ddl_clerk"),
        ObjectRef::server(ObjectKind::Role, "Otterbase ddl Boss"),
        ObjectRef::server(ObjectKind::Database, "otterbase_ddl_shop"),
    ];
    let ddl = writer(&connection);
    let scripts: Vec<_> = objects
        .iter()
        .map(|object| ddl.create(&before, object, Options::default()).unwrap())
        .collect();
    run(session, clean);
    for script in &scripts {
        play(session, script);
    }
    let after = read(&connection, what());
    let ours = |catalog: &Catalog| {
        let server = catalog.server.as_ref().unwrap();
        let mut roles = server.roles.clone();
        roles.retain(|role| objects.iter().any(|object| object.name.name == role.name));
        let mut databases = server.databases.clone();
        databases.retain(|database| database.name == "otterbase_ddl_shop");
        (roles, databases)
    };
    assert_eq!((ours(&before).0.len(), ours(&before).1.len()), (2, 1));
    assert_eq!(ours(&before), ours(&after));
    run(session, clean);
}
