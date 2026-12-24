//! Comparing two databases, against real servers of every kind.

mod common;

use std::sync::{Mutex, PoisonError};

use common::{fetch, place::Place, run};
use otterbase_core::{
    catalog::*,
    compare::{
        self, CompareSchemas, Loaded, SchemaDiff, SchemaPair, Scratch, Snapshot, State, Then,
        Wanted,
    },
    ddl::{ChangeOptions, Options, Renames},
    transfer::{IfExists, Job, JobError, Running},
};

/// What only this test asks a server for.
trait Reads {
    fn read(&self, schemas: &[&str]) -> Loaded;
    fn script(&self, script: &str, like: &str) -> Result<Loaded, JobError>;
    fn scratches(&self) -> usize;
}

impl Reads for Place {
    fn read(&self, schemas: &[&str]) -> Loaded {
        let names = schemas.iter().map(|name| (*name).to_owned()).collect();
        self.work(|connection, control| Loaded::read(connection, Schemas::Named(names), control))
            .unwrap()
    }

    fn script(&self, script: &str, like: &str) -> Result<Loaded, JobError> {
        let (script, like) = (script.to_owned(), like.to_owned());
        self.work(move |connection, control| {
            let names = Loaded::read(connection, Schemas::None, control)?;
            let schema = names.catalog.schema(&like).map(|schema| &**schema);
            Scratch::new(&script, connection, &names.catalog, schema)?.run(connection, control)
        })
    }

    /// The scratch databases that are still there.
    fn scratches(&self) -> usize {
        let from = match self.is_postgres() {
            true => "pg_database where datname",
            false => "information_schema.schemata where schema_name",
        };
        let sql = format!("select 1 from {from} like 'otterbase_compare_%'");
        fetch(&self.session, &sql).unwrap().iter().count()
    }
}

fn differences(
    place: &Place,
    now: &Catalog,
    wanted: &Catalog,
    pairs: &[SchemaPair],
) -> Vec<String> {
    let dialect = place.connection.dialect();
    let server = place.connection.server();
    let diff = SchemaDiff::new(
        now,
        wanted,
        pairs,
        Options::default(),
        Renames::default(),
        dialect,
        (server, server),
    );
    let items = diff.items().iter().filter(|item| item.state != State::Same);
    items
        .map(|item| format!("{} {:?} {:?}", item.object.name, item.state, item.parts))
        .collect()
}

/// Whoever has it is the only one with a scratch database.
static SCRATCH: Mutex<()> = Mutex::new(());

#[test]
fn scripts_and_snapshots_say_what_a_schema_says() {
    let _alone = SCRATCH.lock().unwrap_or_else(PoisonError::into_inner);
    for place in Place::all() {
        let name = "compare_script";
        place.schema(name);
        let tables = "
            create table NAME.a (id int primary key, b varchar(60) not null default 'x');
            create table NAME.c (id int primary key, a int, constraint c_ibfk_1 foreign key (a) references NAME.a (id));
            create view NAME.v as select id, b from NAME.a;
            insert into NAME.a values (1, 'it''s; NAME.a');";
        run(&place.session, &tables.replace("NAME", name));
        let live = place.read(&[name]);

        // A snapshot of it, through a file.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.json.gz");
        Snapshot::new(&live, "x")
            .write(&path, IfExists::Fail)
            .unwrap();
        let read = Snapshot::read(&path).unwrap().loaded();
        let same = [SchemaPair::new(name, name)];
        assert_eq!(
            differences(&place, &live.catalog, &read.catalog, &same),
            [""; 0]
        );

        // The same as a script, with things that must not run.
        let other = "compare_nobody_has_this";
        let harmful = match place.is_postgres() {
            true => format!(
                "create schema {name}; create role compare_role; {tables}
                 alter table NAME.a owner to compare_role; grant select on NAME.a to public;"
            ),
            false => format!(
                "create database {name}; use {name}; create user compare_role; {tables}
                 grant select on NAME.a to compare_role;"
            ),
        };
        let script = harmful.replace("NAME", name);
        let made = place.script(&script, name).unwrap();
        assert!(
            made.notes.iter().any(|note| note.contains("privileges")),
            "{:?}",
            made.notes
        );
        let there = &made
            .catalog
            .schemas
            .iter()
            .find(|schema| !schema.relations.is_empty());
        let there = there.unwrap().name.clone();
        let pairs = [SchemaPair::new(name, &there)];
        assert_eq!(
            differences(&place, &live.catalog, &made.catalog, &pairs),
            [""; 0]
        );
        let roles = match place.is_postgres() {
            true => "select 1 from pg_roles where rolname = 'compare_role'",
            false => "select 1 from mysql.user where user = 'compare_role'",
        };
        assert_eq!(fetch(&place.session, roles).unwrap().iter().count(), 0);

        // As the server's own program writes it.
        if !place.is_postgres() {
            run(
                &place.session,
                &format!(
                    "create trigger {name}.t before insert on {name}.a for each row set new.b = 'y'"
                ),
            );
            let live = place.read(&[name]);
            let dump = "/*!40014 SET FOREIGN_KEY_CHECKS=0 */;
                DROP TABLE IF EXISTS `c`;
                CREATE TABLE `c` (id int primary key, a int, constraint c_ibfk_1 foreign key (a) references a (id));
                CREATE TABLE `a` (id int primary key, b varchar(60) not null default 'x');
                LOCK TABLES `a` WRITE; /*!40000 ALTER TABLE `a` DISABLE KEYS */; UNLOCK TABLES;
                DELIMITER ;;
                /*!50003 CREATE*/ /*!50017 DEFINER=CURRENT_USER*/ /*!50003 TRIGGER `t` BEFORE INSERT ON `a` FOR EACH ROW set new.b = 'y' */;;
                DELIMITER ;
                /*!50001 CREATE ALGORITHM=UNDEFINED */
                /*!50013 DEFINER=CURRENT_USER SQL SECURITY DEFINER */
                /*!50001 VIEW `v` AS select `a`.`id` AS `id`, `a`.`b` AS `b` from `a` */;";
            let made = place.script(dump, name).unwrap();
            let there = made.catalog.schemas[0].name.clone();
            let pairs = [SchemaPair::new(name, &there)];
            assert_eq!(
                differences(&place, &live.catalog, &made.catalog, &pairs),
                [""; 0]
            );
        }

        // A script that fails says where, and leaves nothing.
        let error = place.script("create table a (b int);\n\ncreate table a (b int);", name);
        let error = error.unwrap_err().message;
        assert!(error.contains("Line 3"), "{error}");
        assert!(place.script("select 1", name).is_err());

        // One that names two databases that are there could change them.
        if !place.is_postgres() {
            place.schema(other);
            run(
                &place.session,
                &format!("create table {other}.keep (a int)"),
            );
            for script in [
                format!("drop table {other}.keep; create table {name}.b (a int)"),
                format!("drop table `{other}` . `keep`; create table {name}.b (a int)"),
                format!("/*! drop table {other}.keep */; create table {name}.b (a int)"),
                "create table mysql.b (a int)".to_owned(),
            ] {
                let error = place.script(&script, name);
                assert!(error.is_err(), "{script}: {error:?}");
            }
            // Only one is taken for the script's own.
            let error = place
                .script(&format!("drop table {other}.keep"), name)
                .unwrap_err();
            assert!(error.message.contains("Line 1"), "{error:?}");
            fetch(&place.session, &format!("select * from {other}.keep")).unwrap();
            run(&place.session, &format!("drop schema {other}"));
        }

        // Stopping it in the middle leaves nothing either.
        let sleep = match place.is_postgres() {
            true => "do $$ begin perform pg_sleep(30); end $$",
            false => "create table b as select sleep(30) a",
        };
        let script = format!("create table a (b int); {sleep}");
        let mut running = {
            let connection = place.connection.clone();
            Running::start(move |control| {
                let names = Loaded::read(&connection, Schemas::None, control)?;
                let scratch = Scratch::new(&script, &connection, &names.catalog, None)?;
                scratch.run(&connection, control)
            })
        };
        while let Some(progress) = common::block_on(running.progress()) {
            if progress.step.contains("script") {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(600));
        running.cancel();
        assert!(running.result_blocking().is_err());
        assert_eq!(place.scratches(), 0, "on {}", place.connection.label());
        run(
            &place.session,
            &match place.is_postgres() {
                true => format!("drop schema {name} cascade"),
                false => format!("drop schema {name}"),
            },
        );
    }
}

/// Everything a schedule or the command line would do.
#[test]
fn a_job_changes_a_schema_and_says_what_it_did() {
    let _alone = SCRATCH.lock().unwrap_or_else(PoisonError::into_inner);
    for place in Place::all() {
        let on = place.connection.label().to_string();
        let folder = tempfile::tempdir().unwrap();
        let job = |script: &str, name: &str, change: fn(&mut CompareSchemas)| {
            let path = folder.path().join("wanted.sql");
            std::fs::write(&path, script).unwrap();
            let mut job = CompareSchemas::new(Wanted::Script(path));
            job.schemas = vec![SchemaPair::new(name, name)];
            job.then = Then::Run;
            change(&mut job);
            Job::CompareSchemas(job)
                .start(place.connection.clone())
                .result_blocking()
        };
        let named = |sql: &str, name: &str| match place.is_postgres() {
            true => format!("create schema {name}; {}", sql.replace("NAME", name)),
            false => format!(
                "create database {name}; use {name}; {}",
                sql.replace("NAME", name)
            ),
        };
        let names = |name: &str| -> Vec<String> {
            let catalog = place.read(&[name]).catalog;
            let tables = &catalog.schema(name).unwrap().relations;
            tables
                .iter()
                .map(|table| {
                    let columns = table.columns.iter().map(|c| c.name.as_str());
                    format!("{} {}", table.name, columns.collect::<Vec<_>>().join(" "))
                })
                .collect()
        };

        let name = "compare_job";
        place.schema(name);
        run(
            &place.session,
            "create table compare_job.a (id int primary key, old int);
             create table compare_job.own (id int); insert into compare_job.a values (1, 2)",
        );
        let wanted = named(
            "create table NAME.a (id int primary key, new int); create table NAME.b (id int);",
            name,
        );
        // Without a word about it, neither rows nor tables go.
        let error = job(&wanted, name, |_| ()).unwrap_err();
        assert!(!error.message.is_empty());
        assert_eq!(names(name), ["a id old", "own id"], "{on}: {error:?}");
        job(&wanted, name, |job| job.loses_data = true).unwrap();
        assert_eq!(names(name), ["a id new", "b id", "own id"], "{on}");
        job(&wanted, name, |job| {
            (job.loses_data, job.drops) = (true, true);
        })
        .unwrap();
        assert_eq!(names(name), ["a id new", "b id"], "{on}");
        let report = job(&wanted, name, |_| ()).unwrap();
        assert!(!report.summary.is_empty());

        // What fails in the middle says how far it came, and tells the truth.
        run(
            &place.session,
            "drop table compare_job.a; drop table compare_job.b;
             create table compare_job.z (a int); insert into compare_job.z values (1), (1)",
        );
        let wanted = named(
            "create table NAME.a (id int); create table NAME.z (a int, constraint u unique (a));",
            name,
        );
        let error = job(&wanted, name, |_| ()).unwrap_err().message;
        let now = names(name);
        match place.is_postgres() {
            true => {
                assert!(error.ends_with("Nothing was changed."), "{error}");
                assert_eq!(now, ["z a"]);
            }
            false => {
                let is_made = now.contains(&"a id".to_owned());
                let says = error.ends_with("The first change is final.");
                assert_eq!(is_made, says, "{on}: {error}");
            }
        }

        // Who refers to a table stays if the key does, whatever else goes.
        place.schema(name);
        let tables = "create table NAME.p (id int primary key COLUMNS);";
        let live = tables
            .replace("COLUMNS", ", gone int")
            .replace("NAME", name);
        run(
            &place.session,
            &format!(
                "{live} create table {name}.own (x int, constraint own_p foreign key (x) \
                 references {name}.p (id)); insert into {name}.p values (1, 2); \
                 insert into {name}.own values (1)"
            ),
        );
        let wanted = named(&tables.replace("COLUMNS", ", fresh int"), name);
        job(&wanted, name, |job| job.loses_data = true).unwrap();
        assert_eq!(names(name), ["own x", "p id fresh"], "{on}");
        let rows = fetch(&place.session, &format!("select x from {name}.own")).unwrap();
        assert_eq!(rows.iter().count(), 1, "{on}");
        let own = place.read(&[name]).catalog;
        let own = own.schema(name).unwrap().relation("own").unwrap().clone();
        assert_eq!(own.foreign_keys.len(), 1, "{on}");

        // A key keeps its name until the table goes, which nobody allowed.
        if !place.is_postgres() {
            place.schema(name);
            let tables = "create table NAME.p (id int primary key);
                create table NAME.HOLDER (x int, constraint f foreign key (x) references NAME.p (id));";
            let live = tables.replace("NAME", name).replace("HOLDER", "own");
            run(&place.session, &live);
            let wanted = named(&tables.replace("HOLDER", "other"), name);
            let error = job(&wanted, name, |job| job.loses_data = true).unwrap_err();
            assert!(error.message.contains("compare_job.own"), "{on}: {error:?}");
            assert_eq!(names(name), ["own x", "p id"], "{on}");
        }
        assert_eq!(place.scratches(), 0, "{on}");
        run(
            &place.session,
            &match place.is_postgres() {
                true => format!("drop schema {name} cascade"),
                false => format!("drop schema {name}"),
            },
        );
    }
}

/// They write some things differently, so nobody pretends to have a script.
#[test]
fn different_products_are_only_compared() {
    let places: Vec<_> = Place::all()
        .into_iter()
        .filter(|place| !place.is_postgres())
        .collect();
    let [one, other] = &places[..] else {
        eprintln!("SKIPPED: this needs MySQL and MariaDB");
        return;
    };
    let name = "compare_products";
    for (place, column) in [(one, "a"), (other, "b")] {
        place.schema(name);
        run(
            &place.session,
            &format!("create table {name}.t ({column} int)"),
        );
    }
    let (now, wanted) = (one.read(&[name]), other.read(&[name]));
    let diff = SchemaDiff::new(
        &now.catalog,
        &wanted.catalog,
        &[SchemaPair::new(name, name)],
        Options::default(),
        Renames::default(),
        one.connection.dialect(),
        (&now.server(), &wanted.server()),
    );
    let table = |item: &&compare::Item| item.object.name.name == "t";
    let item = diff.items().iter().find(table).unwrap();
    assert_eq!(item.state, State::Different);
    let chosen = diff.choose(std::slice::from_ref(&item.object));
    assert!(!diff.can_migrate());
    assert!(diff.migrate(&chosen, &ChangeOptions::default()).is_none());
    for place in [one, other] {
        run(&place.session, &format!("drop schema {name}"));
    }
}
