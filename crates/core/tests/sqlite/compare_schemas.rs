//! Comparing the definitions of two files, and making one like the other.

use otterbase_core::{
    catalog::*,
    compare::{
        CompareSchemas, Loaded, SchemaDiff, SchemaPair, Scratch, Snapshot, State, TakeSnapshot,
        Then, Wanted,
    },
    ddl::{ApplyError, ChangeOptions, Options, Renames},
    transfer::{IfExists, Job, JobError, Report, Running},
};

use crate::{
    File,
    rebuild::{self, Dice, play, state, statements, works},
};

fn load(file: &File) -> Loaded {
    let connection = file.connection.clone();
    Running::start(move |control| Loaded::read(&connection, Schemas::User, control))
        .result_blocking()
        .unwrap()
}

fn script(file: &File, script: &str) -> Result<Loaded, JobError> {
    let (connection, script) = (file.connection.clone(), script.to_owned());
    Running::start(move |control| {
        let known = Loaded::read(&connection, Schemas::None, control)?;
        let scratch = Scratch::new(&script, &connection, &known.catalog, None)?;
        // Nothing of it goes through a session, so nobody has to be asked.
        assert_eq!(scratch.sql(), "");
        scratch.run(&connection, control)
    })
    .result_blocking()
}

fn compared(file: &File, now: &Catalog, wanted: &Catalog) -> SchemaDiff {
    let server = file.connection.server();
    SchemaDiff::new(
        now,
        wanted,
        &[SchemaPair::new("main", "main")],
        Options::default(),
        Renames::default(),
        file.connection.dialect(),
        (server, server),
    )
}

fn differences(diff: &SchemaDiff) -> Vec<String> {
    let items = diff.items().iter().filter(|item| item.state != State::Same);
    items
        .map(|item| format!("{} {:?} {:?}", item.object.name, item.state, item.parts))
        .collect()
}

/// A foreign key to something that isn't unique, which SQLite only finds then.
fn is_mismatch(error: &ApplyError) -> bool {
    error.to_string().contains("foreign key mismatch")
}

/// Everything that ends up in a file is found by a script and a snapshot, too,
/// and a migration goes there and back.
fn try_pair(seed: u64) -> Option<bool> {
    let mut dice = Dice(seed ^ 0x0c0a);
    let (a, b) = (
        statements(&rebuild::schema(&mut dice)),
        statements(&rebuild::schema(&mut dice)),
    );
    if !works(&a) || !works(&b) {
        return None;
    }
    let (source, target) = (File::new(&a), File::new(&b));
    let has_rows = dice.one_in(2);
    if has_rows {
        rebuild::fill(&mut dice, &source.other());
    }
    let (now, wanted) = (load(&source), load(&target));
    let say = |what: &str| format!("seed {seed}: {what}\n\nfrom\n{a}\nto\n{b}");

    let tried = script(&source, &b).unwrap_or_else(|error| panic!("{}", say(&error.message)));
    let nothing = compared(&source, &wanted.catalog, &tried.catalog);
    assert_eq!(differences(&nothing), [""; 0], "{}", say("script"));
    let path = source.folder.path().join("a.json.gz");
    Snapshot::new(&wanted, "x")
        .write(&path, IfExists::Fail)
        .unwrap();
    let read = Snapshot::read(&path).unwrap().loaded();
    let nothing = compared(&source, &wanted.catalog, &read.catalog);
    assert_eq!(differences(&nothing), [""; 0], "{}", say("snapshot"));

    let diff = compared(&source, &now.catalog, &read.catalog);
    let all: Vec<_> = diff
        .items()
        .iter()
        .filter(|item| item.state != State::Same)
        .map(|item| item.object.clone())
        .collect();
    let ticked: Vec<_> = match dice.one_in(2) {
        true => all,
        false => all.into_iter().filter(|_| dice.one_in(2)).collect(),
    };
    let chosen = diff.choose(&ticked);
    let migration = diff.migrate(&chosen, &ChangeOptions::default()).unwrap();
    let (there, back) = (migration.plan.to_string(), migration.back.to_string());
    let say = |what: &str| {
        let objects = &chosen.objects;
        say(&format!(
            "{what}\nchosen: {objects:?}\nthere:\n{there}\nback:\n{back}"
        ))
    };
    let before = state(&source.other());
    if let Err(error) = play(&source.connection, migration.plan) {
        // Rows that don't fit. What else can go wrong is tested with the plans.
        assert!(
            has_rows || is_mismatch(&error),
            "{}",
            say(&error.to_string())
        );
        assert_eq!(
            state(&source.other()),
            before,
            "{}",
            say("changed though it failed")
        );
        return Some(false);
    }
    let left = compared(&source, &load(&source).catalog, &wanted.catalog);
    let is_left = |object: &&ObjectRef| {
        let item = left.item(object);
        item.is_some_and(|item| item.state != State::Same)
    };
    let left: Vec<_> = chosen.objects.iter().filter(is_left).collect();
    assert!(
        left.is_empty(),
        "{}",
        say(&format!("still to do: {left:?}"))
    );
    if let Err(error) = play(&source.connection, migration.back) {
        assert!(
            has_rows || is_mismatch(&error),
            "{}",
            say(&error.to_string())
        );
        return Some(false);
    }
    let again = compared(&source, &load(&source).catalog, &now.catalog);
    assert_eq!(differences(&again), [""; 0], "{}", say("not back"));
    Some(true)
}

#[test]
fn random_files_become_like_others() {
    let seeds = match std::env::var("OTTERBASE_TEST_SEEDS") {
        Ok(text) => {
            let (from, to) = text.split_once("..").unwrap();
            from.parse().unwrap()..to.parse().unwrap()
        }
        Err(_) => 0..150_u64,
    };
    let results: Vec<_> = seeds.filter_map(try_pair).collect();
    let went = results.iter().filter(|went| **went).count();
    println!("{} pairs, {went} there and back", results.len());
    assert!(results.len() < 30 || went > results.len() / 4, "{went}");
}

#[test]
fn scripts_run_without_touching_anything() {
    let file = File::new("create table a (id integer primary key); insert into a values (1)");
    let before = state(&file.other());
    let other = file.folder.path().join("other.db").display().to_string();
    // As `sqlite3` dumps it, with more that must not run.
    let dump = format!(
        "PRAGMA foreign_keys=OFF;\nBEGIN TRANSACTION;\n\
         attach '{other}' as x;\nvacuum into '{other}';\ndelete from a;\n\
         CREATE TABLE a (id integer primary key);\nINSERT INTO a VALUES(1);\n\
         PRAGMA writable_schema=ON;\n\
         INSERT INTO sqlite_schema(type,name,tbl_name,rootpage,sql)VALUES('table','find','find',0,\
         'CREATE VIRTUAL TABLE find USING fts5(words)');\n\
         CREATE TABLE IF NOT EXISTS 'find_data'(id INTEGER PRIMARY KEY, block BLOB);\n\
         CREATE TRIGGER t after insert on a begin delete from a; end;\n\
         PRAGMA writable_schema=OFF;\nCOMMIT;\n"
    );
    let made = script(&file, &dump).unwrap();
    assert_eq!(state(&file.other()), before);
    assert!(!std::path::Path::new(&other).exists());
    let diff = compared(&file, &load(&file).catalog, &made.catalog);
    let found: Vec<_> = diff
        .items()
        .iter()
        .filter(|item| item.state != State::Same)
        .map(|item| (item.object.name.name.as_str(), item.state))
        .collect();
    assert_eq!(found, [("a", State::Different), ("find", State::Missing)]);

    let error = script(&file, "create table a (b);\n\ncreate table a (b)").unwrap_err();
    assert!(error.message.starts_with("Line 3: "), "{error}");
    let error = script(&file, "select 1").unwrap_err();
    assert!(error.message.contains("defines nothing"), "{error}");

    // One that never ends can be cancelled.
    let connection = file.connection.clone();
    let mut running = Running::start(move |control| {
        let endless = "create table a as with recursive n (i) as \
                       (select 1 union all select 2 from n) select i from n where i > 2";
        let scratch = Scratch::new(endless, &connection, &Catalog::default(), None)?;
        scratch.run(&connection, control)
    });
    while let Some(progress) = crate::common::block_on(running.progress()) {
        if progress.step.contains("script") {
            break;
        }
    }
    running.cancel();
    let error = running.result_blocking().unwrap_err();
    assert_eq!(error.message, "Cancelled.");
}

/// A table that is only here goes when it has to come along, with its rows.
#[test]
fn who_refers_to_a_table_stays_if_the_key_does() {
    let file = File::new(
        "create table p (id integer primary key, gone text unique); \
         create table own (x integer primary key, p references p on delete cascade); \
         insert into p values (1, 'a'), (2, 'b'); insert into own values (7, 1), (8, 2)",
    );
    let wanted = file.folder.path().join("wanted.sql");
    let run = |sql: &str| {
        std::fs::write(&wanted, sql).unwrap();
        let mut job = CompareSchemas::new(Wanted::Script(wanted.clone()));
        (job.then, job.loses_data) = (Then::Run, true);
        let job = Job::CompareSchemas(job);
        job.start(file.connection.clone()).result_blocking()
    };
    run("create table p (id integer primary key, fresh int not null default 3);").unwrap();
    let rows = |table: &str| rebuild::rows(&file.other(), table);
    assert_eq!(
        rows("p"),
        [
            "integer1 | integer3 | integer1",
            "integer2 | integer3 | integer2"
        ]
    );
    assert_eq!(
        rows("own"),
        [
            "integer7 | integer1 | integer7",
            "integer8 | integer2 | integer8"
        ]
    );
    let broken = "select count(*) from pragma_foreign_key_check";
    assert_eq!(crate::one(&file.session(), broken), "0");
    // Without the key it couldn't stay, and nobody allowed it to go.
    let error = run("create table p (fresh int);").unwrap_err();
    assert!(error.message.contains("own"), "{error}");
    assert_eq!(rows("own").len(), 2);
}

/// What the command line and a schedule do.
#[test]
fn a_job_changes_a_file_and_says_what_it_did() {
    let file = File::new(
        "create table a (id integer primary key, b text, old); insert into a values (1, 'x', 2); \
         create table gone (x); create table side (y)",
    );
    let wanted = file.folder.path().join("wanted.sql");
    std::fs::write(
        &wanted,
        "create table a (id integer primary key, b text not null default '', new integer);\n\
         create index by_b on a (b); create view v as select b from main.a;",
    )
    .unwrap();
    let run = |change: &dyn Fn(&mut CompareSchemas)| -> Result<Report, JobError> {
        let mut job = CompareSchemas::new(Wanted::Script(wanted.clone()));
        change(&mut job);
        let job = Job::CompareSchemas(job);
        job.start(file.connection.clone()).result_blocking()
    };
    let report = run(&|_| {}).unwrap();
    assert_eq!(report.summary, "4 differences");
    assert!(
        report.notes.contains(&"gone is only here.".to_owned())
            || report.notes.contains(&"main.gone is only here.".to_owned()),
        "{:?}",
        report.notes
    );

    // What may run is asked with exactly that.
    let mut job = CompareSchemas::new(Wanted::Script(wanted.clone()));
    (job.then, job.loses_data) = (Then::Run, true);
    let connection = file.connection.clone();
    let sql = Running::start(move |control| job.sql(&connection, control))
        .result_blocking()
        .unwrap();
    assert!(
        sql.contains("CREATE INDEX by_b") || sql.contains("create index by_b"),
        "{sql}"
    );
    assert!(
        !sql.contains("DROP TABLE gone") && !sql.contains("drop schema"),
        "{sql}"
    );

    let before = state(&file.other());
    let error = run(&|job| job.then = Then::Run).unwrap_err();
    assert!(error.message.contains("lose data"), "{error}");
    assert_eq!(state(&file.other()), before);
    let report = run(&|job| (job.then, job.loses_data) = (Then::Run, true)).unwrap();
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("only here stay")),
        "{report:?}"
    );
    assert_eq!(
        rebuild::rows(&file.other(), "a"),
        ["integer1 | text'x' | nullNULL | integer1"]
    );
    assert_eq!(rebuild::tables(&file.other()), ["a", "gone", "side"]);
    run(&|job| (job.then, job.loses_data, job.drops) = (Then::Run, true, true)).unwrap();
    assert_eq!(run(&|_| {}).unwrap().summary, "No differences");
}

#[test]
fn what_no_script_changes_is_said() {
    let file = File::new("create table a (b text not null on conflict replace default 'x')");
    let made = script(&file, "create table a (b text not null default 'x')").unwrap();
    let diff = compared(&file, &load(&file).catalog, &made.catalog);
    assert!(diff.is_same());
    let item = diff
        .items()
        .iter()
        .find(|item| item.object.name.name == "a");
    assert!(item.unwrap().notes[0].contains("ON CONFLICT"));
}

#[test]
fn attached_files_are_compared_as_schemas() {
    let other = File::new(
        "create table t (id integer primary key); create table u (t references t); \
         create view v as select t.id from t; \
         create trigger g after insert on t begin update t set id = 5; end",
    );
    let file = File::new("create table t (id integer primary key)");
    let attached = File::with("", |profile| {
        let name = format!("{}shop", otterbase_core::file_options::ATTACH);
        profile.params.options.insert(name, other.path.clone());
    });
    let (now, wanted) = (load(&file), load(&attached));
    let server = file.connection.server();
    let dialect = file.connection.dialect();
    let mut pairs = SchemaPair::by_name(&now.catalog, &wanted.catalog);
    assert_eq!(pairs.len(), 2);
    // A file can't get another database by itself.
    let notes = SchemaPair::keep_possible(&mut pairs, dialect);
    assert_eq!(
        notes,
        ["Only the other side has shop, so it isn't compared."]
    );
    assert_eq!(pairs, [SchemaPair::new("main", "main")]);

    let pairs = [SchemaPair::new("main", "shop")];
    let diff = SchemaDiff::new(
        &now.catalog,
        &wanted.catalog,
        &pairs,
        Options::default(),
        Renames::default(),
        dialect,
        (server, server),
    );
    let all: Vec<_> = diff
        .items()
        .iter()
        .map(|item| item.object.clone())
        .collect();
    let migration = diff
        .migrate(&diff.choose(&all), &ChangeOptions::default())
        .unwrap();
    play(&file.connection, migration.plan).unwrap();
    assert_eq!(state(&file.other()), state(&other.other()));
}

#[test]
fn a_database_is_no_snapshot() {
    let file = File::new("create table a (id integer primary key)");
    let path = std::path::PathBuf::from(&file.path);
    let error = Snapshot::read(&path).unwrap_err().message;
    assert!(error.contains("is an SQLite database"), "{error}");
    assert!(!Snapshot::is_one(&path));
    let job = |wanted| {
        let job = Job::CompareSchemas(CompareSchemas::new(wanted));
        job.start(file.connection.clone()).result_blocking()
    };
    let error = job(Wanted::Script(path)).unwrap_err().message;
    assert!(error.contains("is an SQLite database"), "{error}");

    let path = file.folder.path().join("a.json");
    let job = Job::Snapshot(TakeSnapshot {
        path: path.clone(),
        if_exists: IfExists::Fail,
        schemas: Vec::new(),
    });
    job.start(file.connection.clone())
        .result_blocking()
        .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    // Nobody who gets it has to know where the file lies.
    let folder = file.folder.path().display().to_string();
    assert!(
        text.contains("test ü.db") && !text.contains(&folder),
        "{text}"
    );
}
