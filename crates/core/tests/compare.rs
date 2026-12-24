//! Comparing two databases, against real servers of every kind.

mod common;

use common::{fetch, open_url, run};
use otterbase_core::{
    Connection, Core, Session,
    catalog::*,
    compare::{Loaded, SchemaDiff, SchemaPair, Scratch, Snapshot, State},
    ddl::{Options, Renames},
    transfer::{Control, IfExists, JobError, Running},
};

const SERVERS: [&str; 3] = [
    "OTTERBASE_TEST_URL",
    "OTTERBASE_TEST_MYSQL_URL",
    "OTTERBASE_TEST_MARIADB_URL",
];

struct Place {
    _core: Core,
    connection: Connection,
    session: Session,
}

impl Place {
    fn all() -> Vec<Self> {
        let urls = SERVERS.iter().filter_map(|variable| {
            let url = std::env::var(variable).ok();
            if url.is_none() {
                eprintln!("SKIPPED: {variable} is not set");
            }
            url
        });
        let places = urls.map(|url| {
            let (core, connection) = open_url(&url, |_| {});
            let session = connection.open_session().recv_blocking().unwrap().unwrap();
            Self {
                _core: core,
                connection,
                session,
            }
        });
        places.collect()
    }

    fn is_postgres(&self) -> bool {
        self.connection.driver().id() == "postgres"
    }

    fn work<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection, &Control) -> Result<T, JobError> + Send + 'static,
    ) -> Result<T, JobError> {
        let connection = self.connection.clone();
        Running::start(move |control| work(&connection, control)).result_blocking()
    }

    /// Makes an empty schema.
    fn schema(&self, name: &str) {
        let cascade = if self.is_postgres() { " cascade" } else { "" };
        run(
            &self.session,
            &format!("drop schema if exists {name}{cascade}"),
        );
        run(&self.session, &format!("create schema {name}"));
    }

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
    let diff = SchemaDiff::new(
        now,
        wanted,
        pairs,
        Options::default(),
        Renames::default(),
        dialect,
    );
    let items = diff.items().iter().filter(|item| item.state != State::Same);
    items
        .map(|item| format!("{} {:?} {:?}", item.object.name, item.state, item.parts))
        .collect()
}

/// One test, so that nobody else has a scratch database meanwhile.
#[test]
fn scripts_and_snapshots_say_what_a_schema_says() {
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
