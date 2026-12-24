//! On the newest of the servers from `scripts/test-debugger up`. Each test
//! has a schema of its own.

use std::{
    pin::pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Wake, Waker},
    thread::Thread,
    time::Duration,
};

use gpui_kit::{
    Entity, TestAppContext,
    component::WindowExt as _,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use otterbase_core::{
    ConnectionProfile, Environment, Session,
    catalog::{Introspect, ObjectKind, ObjectName, ObjectRef, RoutineKind},
    parse_url,
};
use otterbase_store::Store;
use uuid::Uuid;

use super::{DebuggerTab, applies, open};
use crate::{
    guard,
    registry::commands,
    shell,
    state::State,
    tests::{TestApp, connect_to},
};

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    loop {
        match future.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

fn url() -> Option<String> {
    let Ok(urls) = std::env::var("OTTERBASE_TEST_DEBUGGER") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_DEBUGGER is not set");
        return None;
    };
    urls.split_whitespace().last().map(str::to_owned)
}

fn script(schema: &str) -> String {
    format!(
        "drop schema if exists {schema} cascade; create schema {schema};
create table {schema}.river (id int, name text);
create function {schema}.add(n int, label text default 'x') returns int language plpgsql as $$
declare
  total int := 1;
begin
  total := total + n;
  insert into {schema}.river values (n, label);
  raise notice 'total is %', total;
  return total;
end $$;
create function {schema}.fails(n int) returns int language plpgsql as $$
begin
  n := n + 1;
  return n / 0;
end $$;
create function {schema}.plain() returns int language sql as 'select 1';
create function {schema}.shout() returns trigger language plpgsql as $$
begin
  new.name := upper(new.name);
  return new;
end $$;
create trigger shout before update on {schema}.river
  for each row execute function {schema}.shout()"
    )
}

/// The app, and a session next to it to prepare and check things.
struct Setup {
    app: TestApp,
    id: Uuid,
    schema: &'static str,
    name: String,
    session: Session,
    _turn: MutexGuard<'static, ()>,
}

/// Quitting stops everything in this process, also what other tests do.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Setup {
    fn start(schema: &'static str, cx: &mut TestAppContext) -> Option<Self> {
        let url = url()?;
        let setup = Self::start_at(&url, schema, Environment::default(), cx);
        setup.add_extension();
        Some(setup)
    }

    /// The server may be new.
    fn add_extension(&self) {
        let sql = "create extension if not exists pldbgapi";
        block_on(self.session.fetch(sql)).unwrap();
    }

    fn start_at(
        url: &str,
        schema: &'static str,
        environment: Environment,
        cx: &mut TestAppContext,
    ) -> Self {
        let turn = turn();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let core = app.update(|_, cx| State::global(cx).core.clone());
        let session = core.connect(url).recv_blocking().unwrap().unwrap();
        block_on(session.fetch(&script(schema))).unwrap();
        let mut profile = ConnectionProfile::new(parse_url(url).unwrap().0);
        profile.name = "Otters".into();
        profile.environment = environment;
        let name = format!("app-{schema}");
        let options = &mut profile.params.options;
        options.insert("application_name".into(), name.clone());
        let id = connect_to(&mut app, profile);
        let mut setup = Self {
            app,
            id,
            schema,
            name,
            session,
            _turn: turn,
        };
        setup.read_schema();
        setup
    }

    fn read_schema(&mut self) {
        let (id, schema) = (self.id, self.schema);
        self.app.update(|_, cx| {
            let catalogs = State::global(cx).catalogs.clone();
            catalogs.update(cx, |catalogs, cx| {
                catalogs.read(id, Introspect::schema(schema), cx);
            });
        });
        self.app.wait(|_, cx| {
            let catalog = State::global(cx).catalogs.read(cx).catalog(id);
            let catalog = catalog.as_ref();
            catalog
                .and_then(|catalog| catalog.schema(schema))
                .is_some_and(|schema| !schema.routines.is_empty())
        });
    }

    fn sql(&self, sql: &str) -> String {
        let rows = block_on(self.session.fetch(sql)).unwrap();
        let row = rows.iter().next().unwrap();
        row.text(0).to_owned()
    }

    fn object(&self, name: &str, signature: &str) -> ObjectRef {
        ObjectRef {
            kind: ObjectKind::Routine(RoutineKind::Function),
            name: ObjectName {
                schema: self.schema.into(),
                name: name.into(),
            },
            detail: Some(signature.into()),
        }
    }

    /// Opens the tab, and waits for its question.
    fn ask(&mut self, name: &str, signature: &str) -> Entity<DebuggerTab> {
        let (id, object) = (self.id, self.object(name, signature));
        self.app.update(|window, cx| open(id, object, window, cx));
        self.app.wait(|window, cx| window.has_active_dialog(cx));
        self.app
            .update(|_, cx| shell::active::<DebuggerTab>(cx).unwrap())
    }

    /// Debugs `add(5)`, and waits for the first stop.
    fn add(&mut self) -> Entity<DebuggerTab> {
        let tab = self.ask("add", "integer, text");
        self.app.input("5");
        self.app.click_label("Debug");
        self.stops_at(&tab, 5);
        tab
    }

    #[track_caller]
    fn stops_at(&mut self, tab: &Entity<DebuggerTab>, line: usize) {
        self.app.wait(|_, cx| {
            let tab = tab.read(cx);
            tab.is_stopped() && tab.marked().current == Some(line)
        });
    }

    #[track_caller]
    fn ends(&mut self, tab: &Entity<DebuggerTab>) {
        self.app.wait(|_, cx| tab.read(cx).can_start());
    }

    fn value(&mut self, tab: &Entity<DebuggerTab>, name: &str) -> Option<String> {
        self.app.update(|_, cx| {
            let stop = tab.read(cx).stop.as_ref().unwrap();
            let mut all = stop.variables.iter();
            let variable = all.find(|variable| variable.name == name);
            variable.unwrap().value.clone()
        })
    }

    fn texts(&mut self, tab: &Entity<DebuggerTab>) -> Vec<String> {
        self.app
            .update(|_, cx| tab.read(cx).output.read(cx).texts())
    }

    /// Only the app's own session may be left, and no locks.
    #[track_caller]
    fn assert_clean(&mut self, sessions: i64) {
        let left = format!(
            "select (select count(*) from pg_stat_activity where application_name = '{}') \
             || ' ' || (select count(*) from pg_locks where relation = '{}.river'::regclass)",
            self.name, self.schema
        );
        let wanted = format!("{sessions} 0");
        for _ in 0..300 {
            if self.sql(&left) == wanted {
                let sql = format!(
                    "set statement_timeout = '3s'; select {0}.add(1); \
                     delete from {0}.river; reset statement_timeout",
                    self.schema
                );
                block_on(self.session.fetch(&sql)).unwrap();
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
            self.app.update(|_, _| ());
        }
        panic!("{} is left, not {wanted}", self.sql(&left));
    }
}

#[gpui_kit::test]
fn steps_through_a_function(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("otter_dbg_steps", cx) else {
        return;
    };
    let tab = setup.add();
    assert_eq!(setup.value(&tab, "n").as_deref(), Some("5"));
    assert_eq!(setup.value(&tab, "total").as_deref(), Some("1"));
    setup.app.press("f8");
    setup.stops_at(&tab, 6);
    assert_eq!(setup.value(&tab, "total").as_deref(), Some("6"));
    // A changed value counts.
    setup.app.update(|window, cx| {
        let stop = tab.read(cx).stop.clone().unwrap();
        let mut all = stop.variables.into_iter();
        let total = all.find(|variable| variable.name == "total").unwrap();
        assert!(total.has_changed && !total.is_argument);
        super::variables::show_value(tab.downgrade(), total, window, cx);
    });
    setup.app.wait(|window, cx| window.has_active_dialog(cx));
    setup.app.input("41");
    setup.app.press("ctrl-enter");
    setup.app.wait(|window, cx| !window.has_active_dialog(cx));
    setup.app.wait(|_, cx| {
        let stop = tab.read(cx).stop.as_ref();
        stop.is_some_and(|stop| {
            let mut all = stop.variables.iter();
            all.any(|variable| variable.value.as_deref() == Some("41"))
        })
    });
    // A breakpoint by key, on the line where the cursor is.
    setup.app.press("f8");
    setup.stops_at(&tab, 7);
    setup.app.press("down");
    setup.app.press("ctrl-f8");
    setup.app.press("f9");
    setup.stops_at(&tab, 8);
    setup.app.wait(|_, cx| {
        let texts = tab.read(cx).output.read(cx).texts();
        texts.contains(&"NOTICE: total is 41".to_owned())
    });
    setup.app.press("f9");
    setup.app.wait(|_, cx| tab.read(cx).is_undecided());
    let rows = setup
        .app
        .update(|_, cx| tab.read(cx).output.read(cx).rows(cx));
    assert_eq!(rows, 1);
    setup.app.click_label("Undo changes");
    setup.ends(&tab);
    let count = "select count(*) from otter_dbg_steps.river";
    assert_eq!(setup.sql(count), "0");
    setup.assert_clean(1);

    // The same again, but what it does stays.
    setup.app.update(|window, cx| {
        tab.update(cx, |tab, cx| {
            let (launch, _) = tab.last.clone().unwrap();
            tab.start(launch, true, true, window, cx);
        });
    });
    setup.stops_at(&tab, 5);
    setup.app.press("ctrl-f8");
    setup.app.press("f9");
    setup.stops_at(&tab, 8);
    setup.app.press("f9");
    setup.app.wait(|_, cx| tab.read(cx).is_undecided());
    setup.app.click_label("Keep changes");
    setup.ends(&tab);
    assert_eq!(setup.sql(count), "1");
    setup.assert_clean(1);
}

#[gpui_kit::test]
fn leaves_nothing_behind(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("otter_dbg_ends", cx) else {
        return;
    };
    // Stop.
    let tab = setup.add();
    setup.app.press("f8");
    setup.app.press("f8");
    setup.app.press("ctrl-f2");
    setup.ends(&tab);
    // Nothing else may keep the tab alive.
    drop(tab);
    setup.assert_clean(1);
    // Closing the tab.
    let tab = setup.add();
    setup.app.press("f8");
    setup.stops_at(&tab, 6);
    let warning = setup.app.update(|_, cx| {
        let tab = tab.read(cx);
        crate::registry::Document::closing(tab, cx)
    });
    assert!(warning.unwrap().contains("undone"));
    drop(tab);
    setup
        .app
        .update(|window, cx| commands::run("tab.close", window, cx));
    setup.app.wait(|window, cx| window.has_active_dialog(cx));
    setup.app.update(|window, cx| window.click("ok", cx));
    setup
        .app
        .wait(|_, cx| shell::active::<DebuggerTab>(cx).is_none());
    setup.assert_clean(1);
    // Closing the connection.
    let tab = setup.add();
    setup.app.press("f8");
    setup.app.press("f8");
    setup.stops_at(&tab, 7);
    let id = setup.id;
    setup.app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.close(id, cx));
    });
    setup.app.wait(|_, cx| tab.read(cx).can_start());
    setup.assert_clean(0);
}

#[gpui_kit::test]
fn quitting_leaves_nothing_behind(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("otter_dbg_quits", cx) else {
        return;
    };
    let tab = setup.add();
    setup.app.press("f8");
    setup.app.press("f8");
    setup.stops_at(&tab, 7);
    drop(tab);
    // What quitting does before the process ends.
    assert!(otterbase_core::debug::stop_all(Duration::from_secs(3)));
    setup.assert_clean(1);
}

#[gpui_kit::test]
fn waits_for_a_trigger(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("otter_dbg_waits", cx) else {
        return;
    };
    setup.sql("insert into otter_dbg_waits.river values (1, 'inn') returning id::text");
    let tab = setup.ask("shout", "");
    setup.app.press("enter");
    let status = |tab: &Entity<DebuggerTab>, cx: &gpui_kit::App| tab.read(cx).status();
    setup
        .app
        .wait(|_, cx| status(&tab, cx).starts_with("Waiting"));
    let session = setup.session.clone();
    let change = std::thread::spawn(move || {
        let sql = "update otter_dbg_waits.river set name = 'enns' returning name";
        let rows = block_on(session.fetch(sql)).unwrap();
        rows.iter().next().unwrap().text(0).to_owned()
    });
    setup.stops_at(&tab, 3);
    let texts = setup.texts(&tab);
    assert!(
        texts[0].contains("update otter_dbg_waits.river"),
        "{texts:?}"
    );
    setup.app.press("f9");
    // It waits for the next one.
    setup
        .app
        .wait(|_, cx| status(&tab, cx).starts_with("Waiting"));
    assert_eq!(change.join().unwrap(), "ENNS");
    setup.app.press("ctrl-f2");
    setup.ends(&tab);
    setup.assert_clean(1);
}

#[gpui_kit::test]
fn shows_where_it_failed(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("otter_dbg_fails", cx) else {
        return;
    };
    let tab = setup.ask("fails", "integer");
    setup.app.input("1");
    setup.app.click_label("Debug");
    setup.stops_at(&tab, 3);
    setup.app.press("f9");
    setup.ends(&tab);
    let (line, text) = setup.app.update(|_, cx| {
        let tab = tab.read(cx);
        (tab.marked().error, tab.error.clone().unwrap().0)
    });
    assert_eq!(line, Some(4));
    let shows_rows = setup
        .app
        .update(|_, cx| tab.read(cx).output.read(cx).shows_rows());
    assert!(!shows_rows, "an empty result covers the messages");
    assert!(text.contains("line 4 of otter_dbg_fails.fails"), "{text}");
    setup.assert_clean(1);
}

#[gpui_kit::test]
fn asks_on_production(cx: &mut TestAppContext) {
    let Some(url) = url() else {
        return;
    };
    let mut setup = Setup::start_at(&url, "otter_dbg_live", Environment::Production, cx);
    setup.add_extension();
    let tab = setup.ask("add", "integer, text");
    setup.app.input("5");
    setup.app.click_label("Debug");
    // All of the SQL was on show, so that is enough.
    setup.stops_at(&tab, 5);
    setup.app.press("ctrl-f2");
    setup.ends(&tab);
    assert!(!setup.app.update(|_, cx| guard::is_asking(cx)));
    setup.assert_clean(1);
}

#[gpui_kit::test]
fn breakpoints_come_back(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("otter_dbg_back", cx) else {
        return;
    };
    let tab = setup.ask("add", "integer, text");
    setup.app.press("escape");
    setup.app.update(|_, cx| {
        tab.update(cx, |tab, cx| {
            tab.toggle(7, cx);
            // Nothing to stop at, so it takes the next.
            tab.toggle(1, cx);
        });
        assert_eq!(tab.read(cx).breakpoints(), [5, 7]);
    });
    let saved = setup
        .app
        .update(|_, cx| crate::registry::Document::save(tab.read(cx), cx));
    // The function is made anew, and a line is gone.
    setup.sql(
        "drop function otter_dbg_back.add; \
         create function otter_dbg_back.add(n int, label text default 'x') returns int \
         language plpgsql as $$\ndeclare\n  total int := 1;\nbegin\n  total := 2;\n  \
         return total;\nend $$; select '1'",
    );
    let tab = setup
        .app
        .update(|window, cx| shell::open::<DebuggerTab>(saved, window, cx));
    setup.app.wait(|_, cx| tab.read(cx).has_source());
    let lines = setup.app.update(|_, cx| tab.read(cx).breakpoints());
    assert_eq!(lines, [5]);
}

#[gpui_kit::test]
fn only_where_it_works(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("otter_dbg_where", cx) else {
        return;
    };
    let id = setup.id;
    let (add, plain) = (
        setup.object("add", "integer, text"),
        setup.object("plain", ""),
    );
    let table = ObjectRef::new(
        ObjectKind::Relation(otterbase_core::catalog::RelationKind::Table),
        add.name.clone(),
    );
    setup.app.update(|_, cx| {
        assert!(applies(id, &add, cx));
        assert!(!applies(id, &plain, cx));
        assert!(!applies(id, &table, cx));
    });
    let Ok(url) = std::env::var("OTTERBASE_TEST_MYSQL_URL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_MYSQL_URL is not set");
        return;
    };
    let mysql = ConnectionProfile::new(parse_url(&url).unwrap().0);
    let mysql = connect_to(&mut setup.app, mysql);
    let has_debugger = setup.app.update(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        let connection = connections.connection(mysql).unwrap();
        connection.driver().debugger().is_some()
    });
    assert!(!has_debugger);
}

/// An ordinary server, without the library.
#[gpui_kit::test]
fn says_what_a_server_lacks(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_URL is not set");
        return;
    };
    let mut setup = Setup::start_at(&url, "otter_dbg_lacks", Environment::default(), cx);
    let (id, object) = (setup.id, setup.object("add", "integer, text"));
    setup.app.update(|window, cx| open(id, object, window, cx));
    setup
        .app
        .wait(|window, _| window.try_find_by_label("Check again").is_some());
    let has_dialog = setup.app.update(|window, cx| window.has_active_dialog(cx));
    assert!(!has_dialog);
    setup.sql("drop schema otter_dbg_lacks cascade; select '1'");
}

#[gpui_kit::test]
fn creates_the_extension(cx: &mut TestAppContext) {
    let Some(url) = url() else {
        return;
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    let core = app.update(|_, cx| State::global(cx).core.clone());
    let admin = core.connect(&url).recv_blocking().unwrap().unwrap();
    for sql in [
        "drop database if exists otter_dbg_fresh with (force)",
        "create database otter_dbg_fresh",
    ] {
        block_on(admin.fetch(sql)).unwrap();
    }
    drop(app);
    let (server, _) = url.rsplit_once('/').unwrap();
    let url = format!("{server}/otter_dbg_fresh");
    let mut setup = Setup::start_at(&url, "otter_dbg_fresh", Environment::Production, cx);
    let (id, object) = (setup.id, setup.object("add", "integer, text"));
    setup.app.update(|window, cx| open(id, object, window, cx));
    setup
        .app
        .wait(|window, _| window.try_find_by_label("Create extension").is_some());
    setup.app.click_label("Create extension");
    // On production, the guard wants to know.
    setup.app.wait(|_, cx| guard::is_asking(cx));
    let count = "select count(*) from pg_extension where extname = 'pldbgapi'";
    assert_eq!(setup.sql(count), "0");
    setup.app.wait(|window, cx| window.has_active_dialog(cx));
    setup
        .app
        .update(|window, cx| window.click("run-anyway", cx));
    setup
        .app
        .wait(|window, _| window.try_find_by_label("Create extension").is_none());
    assert_eq!(setup.sql(count), "1");
    // It goes on with what was asked for.
    setup.app.wait(|window, cx| window.has_active_dialog(cx));
}
