//! Creates all kinds of objects, writes their DDL, drops them, runs the DDL,
//! and compares both the catalog and what the server says about each object.

use std::collections::BTreeMap;

use otterbase_core::{
    Session,
    catalog::*,
    ddl::{DdlWriter, Options},
};

use crate::{
    Server,
    common::{fetch, run},
    each,
};

const FIXTURE: &str = include_str!("../fixtures/ddl_mysql.sql");
const MYSQL: &str = include_str!("../fixtures/ddl_mysql_8.sql");
const MARIADB: &str = include_str!("../fixtures/ddl_mariadb.sql");
const FIRST: &str = "otter_ddl";
const SECOND: &str = "otter ddl`2";
const DROP: &str = "drop database if exists otter_ddl; drop database if exists `otter ddl``2`; \
    drop user if exists `otter ddl`@`%`, otter_ddl_reader@localhost; \
    drop role if exists otter_ddl_group";

fn read(server: &Server, what: Introspect) -> Catalog {
    let connection = server.open(|params| params.params.database.clear());
    connection
        .introspect(what)
        .recv_blocking()
        .unwrap()
        .unwrap()
}

fn both(server: &Server) -> Catalog {
    read(
        server,
        Introspect {
            schemas: Schemas::Named(vec![FIRST.into(), SECOND.into()]),
            server_objects: true,
            dependents: false,
            mentions: false,
            definitions: true,
            only: None,
        },
    )
}

fn writer(session: &Session) -> &'static dyn DdlWriter {
    let dialect = session.driver().dialect();
    dialect.ddl_for(session.server()).unwrap()
}

/// What `show create` says about every object, by object.
fn shown(session: &Session, catalog: &Catalog) -> BTreeMap<String, String> {
    // Names in the current database would come without it.
    run(session, "use mysql");
    let mut all = BTreeMap::new();
    let mut add = |what: &str, name: &str, trigger: Option<&str>| {
        let quote = |name: &str| format!("`{}`", name.replace('`', "``"));
        let schema = name.split_once('\n').unwrap();
        let target = format!("{}.{}", quote(schema.0), quote(trigger.unwrap_or(schema.1)));
        let rows = fetch(session, &format!("show create {what} {target}")).unwrap();
        let row = rows.iter().next().unwrap();
        let cells: Vec<_> = rows
            .columns()
            .iter()
            .enumerate()
            .filter(|(_, column)| column.name != "Created")
            .map(|(ix, _)| row.text(ix).to_owned())
            .collect();
        // The usual place, which MySQL mentions once a table was altered.
        let mut text = cells
            .join("\n")
            .replace(" /*!50100 TABLESPACE `innodb_system` */", "")
            .replace(" TABLESPACE = `innodb_system`", "");
        if what == "table" {
            // `alter table` turns constants into the character set of the table.
            text = text.replace("_latin1'", "_utf8mb4'");
            // What MariaDB makes of `restrict` while keys aren't checked.
            text = text.replace(" ON DELETE NO ACTION ON UPDATE NO ACTION", "");
            // The order of indexes means nothing, nor does the counter.
            let lines = text.lines().map(|line| {
                let line = line.trim_end_matches(',');
                match line.split_once(" AUTO_INCREMENT=") {
                    Some((before, after)) => {
                        format!("{before} {}", after.split_once(' ').unwrap().1)
                    }
                    None => line.to_owned(),
                }
            });
            let mut lines: Vec<_> = lines.collect();
            let (columns, others): (Vec<_>, Vec<_>) =
                lines.drain(..).partition(|line| line.starts_with("  `"));
            lines = others;
            lines.sort();
            text = columns
                .into_iter()
                .chain(lines)
                .collect::<Vec<_>>()
                .join("\n");
        }
        if matches!(what, "function" | "procedure") {
            text = without_collations(&text);
        }
        if what == "trigger" {
            // MariaDB keeps the words before it as they were typed.
            let body = text.to_lowercase().find("each row").unwrap() + "each row".len();
            text = format!("{}\n{}", cells[1], text[body..].trim_start());
        }
        if what == "view" {
            // A function that was written without its schema stays like that.
            text = text.replace("`otter_ddl`.`tax`", "`tax`");
        }
        all.insert(format!("{what} {target}"), text);
    };
    for schema in catalog.schemas.iter().filter(|schema| schema.loaded) {
        let full = |name: &str| format!("{}\n{name}", schema.name);
        for relation in &schema.relations {
            let what = match relation.kind {
                RelationKind::View => "view",
                _ => "table",
            };
            add(what, &full(&relation.name), None);
            for trigger in &relation.triggers {
                add("trigger", &full(&relation.name), Some(&trigger.name));
            }
        }
        for routine in &schema.routines {
            let what = ObjectKind::Routine(routine.kind).label();
            add(what, &full(&routine.name), None);
        }
        for event in &schema.events {
            add("event", &full(&event.name), None);
        }
        for sequence in &schema.sequences {
            add("sequence", &full(&sequence.name), None);
        }
    }
    all
}

/// Scripts name the collation of every parameter, even where it would be the
/// same without. The catalogs show whether it is.
fn without_collations(text: &str) -> String {
    let mut words = text.split(' ').peekable();
    let mut kept = Vec::new();
    while let Some(word) = words.next() {
        match word.to_lowercase().as_str() {
            "character"
                if words
                    .next_if(|word| word.eq_ignore_ascii_case("set"))
                    .is_some() =>
            {
                kept.extend(rest_of(words.next()));
            }
            "charset" | "collate" => kept.extend(rest_of(words.next())),
            _ => kept.push(word),
        }
    }
    // `in` is what goes without saying.
    let text = kept.join(" ").replace(" )", ")").replace(" ,", ",");
    let text = text.replace("(IN ", "(").replace("(in ", "(");
    // The width that MariaDB adds.
    text.replace("int(11)", "int")
}

/// What stands behind the name of a collation.
fn rest_of(word: Option<&str>) -> Option<&str> {
    let word = word?;
    let end = word.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    end.map(|end| &word[end..])
}

/// Without guesses, which take a while to settle.
fn comparable(catalog: &Catalog) -> Vec<Schema> {
    let schemas = catalog.schemas.iter().filter(|schema| schema.loaded);
    schemas
        .map(|schema| {
            let mut schema = (**schema).clone();
            let relations = schema.relations.iter_mut();
            relations.for_each(|relation| relation.estimated_rows = None);
            schema
        })
        .collect()
}

#[track_caller]
fn assert_same(source: &Catalog, target: &Catalog) {
    let (source, target) = (comparable(source), comparable(target));
    for (a, b) in source.iter().zip(&target) {
        for (a, b) in a.relations.iter().zip(&b.relations) {
            assert_eq!(a, b);
        }
        assert_eq!(a, b);
    }
    assert_eq!(source.len(), target.len());
}

#[test]
fn a_script_creates_the_same_again() {
    each("ddl", |server| {
        let session = &server.session;
        run(session, DROP);
        run(session, FIXTURE);
        run(session, "use otter_ddl");
        run(session, if server.is_maria { MARIADB } else { MYSQL });

        let source = both(server);
        let before = shown(session, &source);
        let writer = writer(session);
        let accounts = [
            "otter ddl@%",
            "otter_ddl_reader@localhost",
            "otter_ddl_group",
        ];
        let accounts = accounts.map(|name| {
            let name = match name == "otter_ddl_group" && !server.is_maria {
                true => "otter_ddl_group@%",
                false => name,
            };
            ObjectRef::server(ObjectKind::Role, name)
        });
        let roles = accounts.each_ref().map(|account| {
            let script = writer.create(&source, account, Options::default());
            script.unwrap_or_else(|| panic!("{account:?}")).to_string()
        });
        // The group first, since the others belong to it.
        let roles: Vec<_> = roles.into_iter().rev().collect();
        let script = writer.create_all(&source, Options::default()).to_string();
        if let Ok(directory) = std::env::var("OTTERBASE_DDL_KEEP") {
            let name = if server.is_maria { "mariadb" } else { "mysql" };
            let text = format!("{}\n{script}", roles.join("\n"));
            std::fs::write(format!("{directory}/{name}.sql"), text).unwrap();
        }

        run(session, DROP);
        roles.iter().for_each(|sql| run(session, sql));
        let modes = "select concat(@@sql_mode, @@collation_connection, @@time_zone)";
        let modes_before = crate::cell(session, modes);
        run(session, &script);
        assert_eq!(crate::cell(session, modes), modes_before);

        let target = both(server);
        let after = shown(session, &target);
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>()
        );
        for (name, text) in &before {
            let text = match server.is_maria {
                true => text.clone(),
                // MySQL has this nowhere but in this one statement.
                false => text.replace("ALGORITHM=MERGE", "ALGORITHM=UNDEFINED"),
            };
            assert_eq!(text, after[name], "{name}");
        }
        assert_same(&source, &target);
        let role = |catalog: &Catalog, account: &ObjectRef| {
            let server = catalog.server.clone().unwrap();
            let mut roles = server.roles.iter();
            let role = roles.find(|role| role.name == account.name.name);
            let mut role = role.cloned().unwrap();
            // Nobody can log in before there is a new password.
            role.can_login = false;
            role
        };
        for account in &accounts {
            assert_eq!(role(&source, account), role(&target, account));
        }

        single_objects(server, &source);
        run(session, DROP);
    });
}

/// Drops each object and creates it again from a catalog of nothing else.
fn single_objects(server: &Server, source: &Catalog) {
    let session = &server.session;
    let writer = writer(session);
    let expected = shown(session, source);
    run(session, "set foreign_key_checks = 0");
    for schema in source.schemas.iter().filter(|schema| schema.loaded) {
        let name = |name: &str| ObjectName::new(schema.name.clone(), name);
        let mut objects = Vec::new();
        for relation in &schema.relations {
            let part =
                |kind, detail: &str| ObjectRef::new(kind, name(&relation.name)).with_detail(detail);
            objects.push(ObjectRef::new(
                ObjectKind::Relation(relation.kind),
                name(&relation.name),
            ));
            let triggers = relation.triggers.iter();
            // Alone, one lands behind the others of its table.
            if relation.triggers.len() == 1 {
                objects.extend(triggers.map(|t| part(ObjectKind::Trigger, &t.name)));
            }
            let keys = relation.foreign_keys.iter();
            objects.extend(keys.map(|key| part(ObjectKind::ForeignKey, &key.name)));
            let checks = relation.constraints.iter();
            let checks = checks.filter(|c| c.kind == ConstraintKind::Check && c.columns.is_empty());
            objects.extend(checks.map(|check| part(ObjectKind::Constraint, &check.name)));
            if relation.foreign_keys.is_empty() && relation.name != "parents" {
                let indexes = relation.indexes.iter().filter(|index| !index.primary);
                objects.extend(indexes.map(|index| part(ObjectKind::Index, &index.name)));
            }
        }
        let routines = schema.routines.iter().map(|routine| {
            ObjectRef::new(ObjectKind::Routine(routine.kind), name(&routine.name))
                .with_detail(&routine.signature)
        });
        objects.extend(routines);
        let events = schema.events.iter();
        objects.extend(events.map(|e| ObjectRef::new(ObjectKind::Event, name(&e.name))));
        let sequences = schema.sequences.iter();
        objects.extend(sequences.map(|s| ObjectRef::new(ObjectKind::Sequence, name(&s.name))));
        for object in objects {
            let catalog = read(server, Introspect::object(&object));
            let script = writer.create(&catalog, &object, Options::default());
            let script = script.unwrap_or_else(|| panic!("{object:?}")).to_string();
            run(session, &format!("{};\n{script}", writer.drop(&object)));
            let bare = Options {
                owners: false,
                privileges: false,
                comments: false,
            };
            let plain = writer.create(&catalog, &object, bare).unwrap().to_string();
            assert!(!plain.contains("DEFINER="), "{plain}");
            run(session, &format!("{};\n{plain}", writer.drop(&object)));
            run(session, &format!("{};\n{script}", writer.drop(&object)));
        }
    }
    run(session, "set foreign_key_checks = 1");
    let after = shown(session, &both(server));
    for (name, text) in &expected {
        assert_eq!(text, &after[name], "{name}");
    }
}
