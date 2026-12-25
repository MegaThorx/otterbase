//! The page and its dialog in a window without a screen.

use std::time::Duration;

use gpui_kit::{TestAppContext, component::WindowExt as _, test::TestWindowExt as _};
use otterbase_core::{
    ConnectionProfile, Environment, parse_url,
    schedule::{Clock, Plan, Step, When},
};
use otterbase_store::{RunState, Schedule, Store};
use uuid::Uuid;

use super::{editor, editor::testing, scheduler::scheduler, with_date};
use crate::{
    state::State,
    tests::{TestApp, connect_to},
};

fn schedule(profile: &ConnectionProfile, sql: &str) -> Schedule {
    Schedule {
        id: Uuid::new_v4(),
        is_paused: false,
        plan: Plan {
            name: "Nightly".into(),
            when: When::Daily {
                at: Clock::new(3, 0),
            },
            catch_up: true,
            steps: vec![Step {
                id: Uuid::new_v4(),
                connection: profile.id,
                connection_name: profile.name.clone(),
                job: editor::sql_job(sql.into()),
                keep: None,
                agreed: None,
            }],
            go_on: false,
            mail: None,
        },
    }
}

fn stored(app: &TestApp) -> Vec<Schedule> {
    app.store.schedules().list().recv_blocking().unwrap()
}

#[gpui_kit::test]
fn production_asks_once_and_again_after_a_change(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        eprintln!("skipped: OTTERBASE_TEST_URL is not set");
        return;
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    let mut live = ConnectionProfile::new(parse_url(&url).unwrap().0);
    (live.name, live.environment) = ("Live".into(), Environment::Production);
    connect_to(&mut app, live.clone());

    // Reading is fine without a question.
    let reads = schedule(&live, "select 1");
    let form = app.update(|window, cx| {
        let form = testing::open(reads, window, cx);
        form.submit(window, cx);
        form
    });
    app.wait(|_, cx| !form.is_checking(cx));
    let saved = stored(&app);
    assert_eq!(saved[0].plan.steps[0].agreed, None);

    let mut job = schedule(&live, "create temp table a (b int)");
    let mut submit = |job: &Schedule, yes: bool, asks: bool| {
        let job = job.clone();
        let form = app.update(|window, cx| {
            window.close_all_dialogs(cx);
            let form = testing::open(job, window, cx);
            form.submit(window, cx);
            form
        });
        if asks {
            app.wait(|window, cx| {
                // On top of the form.
                crate::guard::is_asking(cx) && window.has_active_dialog(cx)
            });
            app.press(if yes { "enter" } else { "escape" });
        }
        app.wait(|_, cx| !form.is_checking(cx));
        let error = app.update(|_, cx| form.error(cx));
        (error, stored(&app))
    };
    let (error, saved) = submit(&job, false, true);
    assert!(error.unwrap().contains("didn't agree"));
    assert_eq!(saved.len(), 1);
    let (error, saved) = submit(&job, true, true);
    assert_eq!(error, None);
    let step = |saved: &[Schedule]| saved[1].plan.steps[0].clone();
    let agreed = step(&saved).agreed.unwrap();
    // The same work isn't asked about again, even at another time.
    job = saved[1].clone();
    job.plan.when = When::Minutes(5);
    let (error, saved) = submit(&job, true, false);
    assert_eq!((error, step(&saved).agreed), (None, Some(agreed.clone())));
    // Something else is.
    job.plan.steps[0].job = editor::sql_job("create temp table a (c int)".into());
    let (_, saved) = submit(&job, true, true);
    assert_ne!(step(&saved).agreed.unwrap(), agreed);
}

#[gpui_kit::test]
fn an_open_connection_that_became_production_asks_too(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        eprintln!("skipped: OTTERBASE_TEST_URL is not set");
        return;
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    let mut profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    connect_to(&mut app, profile.clone());
    profile.environment = Environment::Production;
    app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |all, cx| all.save(profile.clone(), cx));
    });
    let job = schedule(&profile, "create temp table a (b int)");
    app.update(|window, cx| testing::open(job, window, cx).submit(window, cx));
    app.wait(|_, cx| crate::guard::is_asking(cx));
}

#[gpui_kit::test]
fn the_page_knows_the_jobs_and_how_they_went(cx: &mut TestAppContext) {
    let store = Store::in_memory();
    let profile = ConnectionProfile::new(parse_url("postgres://a@b/c").unwrap().0);
    let job = schedule(&profile, "select 1");
    let schedules = store.schedules();
    schedules.save(&job).recv_blocking().unwrap();
    let run = schedules.begin(job.id, false, RunState::Running, "");
    let run = run.recv_blocking().unwrap();
    let finish = schedules.finish(run, RunState::Failed, "It broke.", "the log");
    finish.recv_blocking().unwrap();

    let mut app = TestApp::start(store.clone(), cx);
    app.update(|window, cx| crate::registry::commands::run("schedule.open", window, cx));
    app.wait(|_, cx| {
        let scheduler = scheduler(cx).read(cx);
        let last = scheduler.last.get(&job.id);
        last.is_some_and(|run| run.summary == "It broke.") && scheduler.next(&job).is_some()
    });
    // The notice at the start is shown only once.
    app.wait(|_, _| {
        store
            .schedules()
            .unseen()
            .recv_blocking()
            .unwrap()
            .is_empty()
    });
    app.update(|_, cx| scheduler(cx).update(cx, |s, cx| s.pause(job.id, true, cx)));
    app.wait(|_, cx| scheduler(cx).read(cx).jobs.iter().all(|job| job.is_paused));
    let paused = app.update(|_, cx| {
        let scheduler = scheduler(cx).read(cx);
        scheduler.next(&scheduler.jobs[0])
    });
    assert_eq!(paused, None);
    app.update(|_, cx| scheduler(cx).update(cx, |s, cx| s.delete(job.id, cx)));
    app.wait(|_, cx| scheduler(cx).read(cx).jobs.is_empty());
    assert!(stored(&app).is_empty());
}

#[gpui_kit::test]
fn jobs_are_chosen_and_opened_with_the_keyboard(cx: &mut TestAppContext) {
    let store = Store::in_memory();
    let profile = ConnectionProfile::new(parse_url("postgres://a@b/c").unwrap().0);
    let mut second = schedule(&profile, "select 2");
    second.plan.name = "Weekly".into();
    for job in [&schedule(&profile, "select 1"), &second] {
        store.schedules().save(job).recv_blocking().unwrap();
    }
    let mut app = TestApp::start(store, cx);
    app.update(|window, cx| crate::registry::commands::run("schedule.open", window, cx));
    app.wait(|_, cx| scheduler(cx).read(cx).jobs.len() == 2);
    let shown = |app: &mut TestApp, id: Uuid| {
        app.update(|_, _| ());
        app.update(|window, _| {
            let card = window.try_find(("job", id.as_u128() as u64));
            card.is_some_and(|card| card.selected() == Some(true))
        })
    };
    app.press("up");
    assert!(!shown(&mut app, second.id));
    app.press("down");
    assert!(shown(&mut app, second.id));
    app.press("enter");
    app.pass(Duration::from_millis(500));
    assert!(app.update(|window, cx| window.has_active_dialog(cx)));
    // A click next to the form doesn't throw away what was typed.
    let card = ("job", second.id.as_u128() as u64);
    app.update(|window, cx| window.click(card, cx));
    app.pass(Duration::from_millis(500));
    assert!(app.update(|window, cx| window.has_active_dialog(cx)));
    app.press("escape");
    app.pass(Duration::from_millis(500));
    assert!(!app.update(|window, cx| window.has_active_dialog(cx)));
}

#[test]
fn proposed_names_get_a_date_of_their_own() {
    let path = std::path::Path::new("/2026-12-24/shop-2026-12-24.dump");
    let named = with_date(path, "2026-12-24").unwrap();
    assert_eq!(named, std::path::Path::new("/2026-12-24/shop-{date}.dump"));
    assert_eq!(
        with_date(std::path::Path::new("/a/shop.dump"), "2026-12-24"),
        None
    );
}
