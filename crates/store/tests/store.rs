use std::{
    fs,
    time::{Duration, SystemTime},
};

use otterbase_core::{ConnectionProfile, LogEntry, Origin, catalog::VirtualKey, parse_url};
use otterbase_store::*;
use serde_json::json;
use uuid::Uuid;

fn profile(name: &str) -> ConnectionProfile {
    let (params, _) = parse_url("postgres://me:hunter2@localhost/shop").unwrap();
    let mut profile = ConnectionProfile::new(params);
    profile.name = name.to_owned();
    profile
}

fn entry(sql: &str) -> LogEntry {
    LogEntry {
        session: 1,
        profile: None,
        connection: "me@localhost/shop".into(),
        origin: Origin::User,
        sql: sql.into(),
        started: SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_123),
        elapsed: Duration::from_micros(1_500),
        rows: Some(3),
        error: None,
    }
}

#[test]
fn everything_is_there_after_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    // The folder is made if it is missing.
    let path = folder.path().join("a/b");
    let (store, opened) = Store::open(Some(path.clone()));
    opened.recv_blocking().unwrap();

    let group = Folder {
        id: Uuid::new_v4(),
        parent: None,
        name: "Work".into(),
    };
    store
        .connections()
        .save_folder(&group)
        .recv_blocking()
        .unwrap();
    let (mut first, second) = (profile("first"), profile("second"));
    first.folder = Some(group.id);
    // Replies don't have to be waited for.
    drop(store.connections().save(&first));
    drop(store.connections().save(&second));
    first.name = "renamed".into();
    drop(store.connections().save(&first));
    let document = StoredDocument {
        id: Uuid::new_v4(),
        kind: "query".into(),
        connection_id: Some(first.id),
        state: json!({ "cursor": 3 }),
        text: "select '🦦'".into(),
    };
    drop(store.documents().save(document.clone()));
    drop(store.settings().set("grid.page", &json!(500)));
    drop(store.layouts().set("main", json!({ "left": 200 })));
    store.flush().recv_blocking().unwrap();
    drop(store);

    let (store, opened) = Store::open(Some(path.clone()));
    opened.recv_blocking().unwrap();
    let list = || store.connections().list().recv_blocking().unwrap();
    assert_eq!(list(), [first.clone(), second.clone()]);
    drop(store.connections().reorder(vec![second.id, first.id]));
    assert_eq!(list()[0].name, "second");
    assert_eq!(
        store.connections().folders().recv_blocking().unwrap(),
        std::slice::from_ref(&group)
    );
    drop(store.connections().delete_folder(group.id));
    assert_eq!(list()[1].folder, None);
    drop(store.connections().delete(first.id));
    assert_eq!(list().len(), 1);

    assert_eq!(
        store.documents().list().recv_blocking().unwrap(),
        std::slice::from_ref(&document)
    );
    drop(store.documents().delete(document.id));
    assert!(store.documents().list().recv_blocking().unwrap().is_empty());
    let settings = store.settings().all().recv_blocking().unwrap();
    assert_eq!(settings["grid.page"], 500);
    drop(store.settings().reset("grid.page"));
    assert!(store.settings().all().recv_blocking().unwrap().is_empty());
    let layout = store.layouts().get("main").recv_blocking().unwrap();
    assert_eq!(layout, Some(json!({ "left": 200 })));
    assert_eq!(store.layouts().get("other").recv_blocking().unwrap(), None);
    drop(store);

    for file in fs::read_dir(&path).unwrap() {
        // SQLite may still be removing its temporary files.
        let Ok(bytes) = fs::read(file.unwrap().path()) else {
            continue;
        };
        assert!(!bytes.windows(7).any(|window| window == b"hunter2"));
    }
}

#[test]
fn history_can_be_searched_and_read_in_steps() {
    let store = Store::in_memory();
    for ix in 0..10 {
        drop(store.history().add(&entry(&format!("select {ix}"))));
    }
    drop(store.history().add(&entry("DELETE from a")));
    let list = |filter| store.history().list(filter).recv_blocking().unwrap();
    let newest = list(HistoryFilter {
        limit: 3,
        ..HistoryFilter::default()
    });
    assert_eq!(newest[0].sql, "DELETE from a");
    assert_eq!(newest[0].elapsed, Duration::from_micros(1_500));
    assert_eq!(newest[0].started, entry("").started);
    let older = list(HistoryFilter {
        before: Some(newest[2].id),
        ..HistoryFilter::default()
    });
    assert_eq!((older.len(), older[0].sql.as_str()), (8, "select 7"));
    let found = list(HistoryFilter {
        text: "delete".into(),
        ..HistoryFilter::default()
    });
    assert_eq!(found.len(), 1);
    let other = list(HistoryFilter {
        connection_id: Some(Uuid::new_v4()),
        ..HistoryFilter::default()
    });
    assert!(other.is_empty());
    drop(store.history().delete(found[0].id));
    drop(store.history().trim(4));
    let left = list(HistoryFilter::default());
    let left: Vec<_> = left.iter().map(|entry| entry.sql.as_str()).collect();
    assert_eq!(left, ["select 9", "select 8", "select 7", "select 6"]);
    drop(store.history().trim(100));
    assert_eq!(list(HistoryFilter::default()).len(), 4);
    drop(store.history().trim(0));
    assert!(list(HistoryFilter::default()).is_empty());
    drop(store.history().add(&entry("select 1")));
    drop(store.history().clear());
    assert!(list(HistoryFilter::default()).is_empty());
}

#[test]
fn snippets() {
    let store = Store::in_memory();
    let mut snippet = Snippet {
        id: Uuid::new_v4(),
        name: "Counting".into(),
        folder: String::new(),
        abbreviation: Some("cnt".into()),
        sql: "select count(*) from ".into(),
        connection_id: None,
    };
    drop(store.snippets().save(&snippet));
    snippet.name = "Count".into();
    drop(store.snippets().save(&snippet));
    assert_eq!(
        store.snippets().list().recv_blocking().unwrap(),
        [snippet.clone()]
    );
    // A connection that was never saved can't hold it back.
    snippet.connection_id = Some(Uuid::new_v4());
    drop(store.snippets().save(&snippet));
    let saved = store.snippets().list().recv_blocking().unwrap();
    assert_eq!(saved[0].connection_id, None);
    drop(store.snippets().delete(snippet.id));
    assert!(store.snippets().list().recv_blocking().unwrap().is_empty());
}

#[test]
fn a_file_that_cannot_be_used_is_reported_and_replaced_by_memory() {
    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("otterbase.db"), "this is no database").unwrap();
    for path in [
        Some(folder.path().to_owned()),
        // No folder can be made in a file.
        Some(folder.path().join("otterbase.db").join("x")),
        None,
    ] {
        let (store, opened) = Store::open(path);
        assert!(opened.recv_blocking().is_err());
        store
            .connections()
            .save(&profile("a"))
            .recv_blocking()
            .unwrap();
        assert_eq!(store.connections().list().recv_blocking().unwrap().len(), 1);
    }
    // The broken file is left for the user to look at.
    let left = fs::read(folder.path().join("otterbase.db")).unwrap();
    assert_eq!(left, b"this is no database");
}

#[test]
fn a_connection_from_a_newer_version_is_kept() {
    let store = Store::in_memory();
    drop(store.run(|db| {
        db.execute(
            "insert into connections (id, profile) values ('x', '{\"new\": 1}')",
            [],
        )?;
        Ok(())
    }));
    assert!(
        store
            .connections()
            .list()
            .recv_blocking()
            .unwrap()
            .is_empty()
    );
    let kept = store.run(|db| {
        Ok(db.query_row("select count(*) from connections", [], |r| {
            r.get::<_, i64>(0)
        })?)
    });
    assert_eq!(kept.recv_blocking().unwrap(), 1);
}

#[test]
fn diagrams_and_virtual_keys_go_with_their_connection() {
    let store = Store::in_memory();
    let connection = profile("a");
    store
        .connections()
        .save(&connection)
        .recv_blocking()
        .unwrap();
    let place = Place {
        connection: connection.id,
        database: "shop".into(),
    };
    let diagrams = store.diagrams();
    let mut diagram = StoredDiagram {
        id: Uuid::new_v4(),
        place: place.clone(),
        name: "public".into(),
        state: json!({ "x": 1 }),
    };
    drop(diagrams.save(&diagram));
    diagram.state = json!({ "x": 2 });
    drop(diagrams.save(&diagram));
    let list = || diagrams.list(&place).recv_blocking().unwrap();
    assert_eq!(list(), [diagram.clone()]);
    let state = diagrams.state(diagram.id).recv_blocking().unwrap();
    assert_eq!(state, Some(diagram.state.clone()));
    let other = Place {
        database: "other".into(),
        ..place.clone()
    };
    assert!(diagrams.list(&other).recv_blocking().unwrap().is_empty());

    let key = VirtualKey {
        columns: vec!["a".into()],
        referenced_columns: vec!["id".into()],
        ..VirtualKey::default()
    };
    drop(diagrams.save_virtual_keys(&place, &[]));
    drop(diagrams.save_virtual_keys(&place, std::slice::from_ref(&key)));
    let keys = || diagrams.virtual_keys().recv_blocking().unwrap();
    assert_eq!(keys(), [(place.clone(), vec![key.clone()])]);
    // One that isn't saved, such as the one of the command line.
    let unknown = Place {
        connection: Uuid::new_v4(),
        ..place.clone()
    };
    diagrams
        .save_virtual_keys(&unknown, &[key])
        .recv_blocking()
        .unwrap();
    assert_eq!(keys().len(), 1);

    // Changing the connection keeps them, and removing it doesn't.
    store
        .connections()
        .save(&connection)
        .recv_blocking()
        .unwrap();
    assert_eq!((list().len(), keys().len()), (1, 1));
    store
        .connections()
        .delete(connection.id)
        .recv_blocking()
        .unwrap();
    assert!(list().is_empty() && keys().is_empty());
}

mod schedules {
    use otterbase_core::schedule::{Clock, Plan, When, Written};
    use otterbase_store::{RunState, Schedule, Store};
    use uuid::Uuid;

    fn schedule() -> Schedule {
        Schedule {
            id: Uuid::new_v4(),
            plan: Plan {
                name: "Nightly".into(),
                when: When::Daily {
                    at: Clock::new(3, 0),
                },
                catch_up: true,
                steps: Vec::new(),
                go_on: false,
                mail: None,
            },
            is_paused: false,
        }
    }

    #[test]
    fn runs_are_remembered_until_the_job_is_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let open = || {
            let (store, opened) = Store::open(Some(folder.path().into()));
            opened.recv_blocking().unwrap();
            store
        };
        // The window and the command line, at the same time.
        let (window, line) = (open(), open());
        let mut job = schedule();
        window.schedules().save(&job).recv_blocking().unwrap();
        let begin = |state, summary| {
            let begun = line.schedules().begin(job.id, false, state, summary);
            begun.recv_blocking().unwrap()
        };
        let first = begin(RunState::Running, "Starting");
        let progress = line.schedules().progress(first, "Half", "a");
        progress.recv_blocking().unwrap();
        let runs = || window.schedules().runs(job.id).recv_blocking().unwrap();
        assert_eq!(
            (runs()[0].summary.as_str(), runs()[0].ended),
            ("Half", None)
        );
        let done = line
            .schedules()
            .finish(first, RunState::Failed, "No server", "a\nb");
        done.recv_blocking().unwrap();
        begin(RunState::Skipped, "Still running");
        let found = runs();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].state, RunState::Skipped);
        assert_eq!(
            (found[1].state, found[1].log.as_str()),
            (RunState::Failed, "a\nb")
        );
        assert!(found[1].ended.unwrap() >= found[1].started);

        let unseen = || window.schedules().unseen().recv_blocking().unwrap();
        assert_eq!(unseen().len(), 1);
        window
            .schedules()
            .mark_seen(vec![first])
            .recv_blocking()
            .unwrap();
        assert!(unseen().is_empty());

        // Saving it again keeps its history, deleting it doesn't.
        (job.is_paused, job.plan.name) = (true, "Renamed".into());
        window.schedules().save(&job).recv_blocking().unwrap();
        assert_eq!(runs().len(), 2);
        let saved = line.schedules().get(job.id).recv_blocking().unwrap();
        assert_eq!(saved.as_ref(), Some(&job));
        window.schedules().delete(job.id).recv_blocking().unwrap();
        assert!(runs().is_empty());
        assert!(line.schedules().list().recv_blocking().unwrap().is_empty());
    }

    #[test]
    fn files_belong_to_a_step_of_a_run() {
        let store = Store::in_memory();
        let job = schedule();
        store.schedules().save(&job).recv_blocking().unwrap();
        let (step, other) = (Uuid::new_v4(), Uuid::new_v4());
        let file = |name: &str| Written {
            path: name.into(),
            is_folder: false,
            size: 3,
            modified: "1".into(),
        };
        let add = |step, run, files| {
            let added = store.schedules().add_files(job.id, step, run, files);
            added.recv_blocking().unwrap();
        };
        add(step, 1, vec![file("a"), file("b")]);
        add(other, 1, vec![file("c")]);
        add(step, 2, vec![file("d")]);
        let files = |step| {
            store
                .schedules()
                .files(job.id, step)
                .recv_blocking()
                .unwrap()
        };
        assert_eq!(
            files(step),
            [(2, vec![file("d")]), (1, vec![file("a"), file("b")])]
        );
        let forgotten = store.schedules().forget_files(job.id, step, vec![1]);
        forgotten.recv_blocking().unwrap();
        assert_eq!(files(step), [(2, vec![file("d")])]);
        assert_eq!(files(other).len(), 1);
    }

    #[test]
    fn a_run_that_was_cut_off_ends() {
        let store = Store::in_memory();
        let job = schedule();
        store.schedules().save(&job).recv_blocking().unwrap();
        let begun = store
            .schedules()
            .begin(job.id, true, RunState::Running, "x");
        begun.recv_blocking().unwrap();
        store
            .schedules()
            .end_lost(job.id, "Cut off")
            .recv_blocking()
            .unwrap();
        let runs = store.schedules().last_runs().recv_blocking().unwrap();
        assert_eq!(
            (runs[0].state, runs[0].summary.as_str()),
            (RunState::Failed, "Cut off")
        );
        assert!(runs[0].by_hand && runs[0].ended.is_some());
    }
}
