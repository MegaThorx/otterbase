//! On the newest of the servers from `scripts/test-admin up`, which nobody
//! else uses. Each test only touches what it created.

use std::{
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread::Thread,
    time::Duration,
};

use gpui_kit::test::TestQueryExt as _;
use gpui_kit::{Entity, TestAppContext, component::WindowExt as _, test::TestWindowExt as _};
use otterbase_core::{
    ConnectionProfile, Environment, LogEntry, Origin, Session, TransactionState,
    admin::{Grantee, MaintenanceTarget, MaintenanceTask, ServerSession, TipKind},
    catalog::{ObjectKind, ObjectName, ObjectRef, RelationKind},
    parse_url,
};
use otterbase_store::Store;
use uuid::Uuid;

use super::{Administration, Section, activity, maintenance, open, server::Server};
use crate::{
    features::{explain::PlanView, query, query::QueryEditor, value_search},
    registry::{TreeNode, commands},
    shell,
    state::State,
    tests::{TestApp, connect_to},
    ui::RecordTableExt as _,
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

/// The app, and a session next to it to prepare and check things.
struct Setup {
    app: TestApp,
    id: Uuid,
    session: Session,
}

impl Setup {
    fn start(cx: &mut TestAppContext) -> Option<Self> {
        Self::start_as(Environment::default(), cx)
    }

    fn start_as(environment: Environment, cx: &mut TestAppContext) -> Option<Self> {
        let Ok(urls) = std::env::var("OTTERBASE_TEST_ADMIN") else {
            eprintln!("SKIPPED: OTTERBASE_TEST_ADMIN is not set");
            return None;
        };
        Self::start_at(urls.split_whitespace().last().unwrap(), environment, cx)
    }

    fn start_at(url: &str, environment: Environment, cx: &mut TestAppContext) -> Option<Self> {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let mut profile = ConnectionProfile::new(parse_url(url).unwrap().0);
        profile.name = "Live".into();
        profile.environment = environment;
        let id = connect_to(&mut app, profile);
        let opened = app.update(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            connections.connection(id).unwrap().open_session()
        });
        let session = opened.recv_blocking().unwrap().unwrap();
        Some(Self { app, id, session })
    }

    fn sql(&self, sql: &str) -> Option<String> {
        let rows = block_on(self.session.fetch(sql)).unwrap();
        rows.iter().next().and_then(|row| row.string(0))
    }

    fn open(&mut self, section: Section) -> Entity<Administration> {
        let id = self.id;
        self.app.update(|window, cx| open(id, section, window, cx))
    }

    fn log(&mut self) -> Vec<Arc<LogEntry>> {
        self.app
            .update(|_, cx| State::global(cx).core.log().recent())
    }

    /// How often the list of tables was read.
    fn reads(&mut self) -> usize {
        let log = self.log();
        let is_read = |entry: &&Arc<LogEntry>| entry.sql.contains("n_dead_tup");
        log.iter().filter(is_read).count()
    }

    #[track_caller]
    fn wait_for_more_reads(&mut self, than: usize) {
        for _ in 0..200 {
            if self.reads() > than {
                return;
            }
            self.app.pass(Duration::from_millis(50));
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the tables were not read again");
    }

    fn click(&mut self, id: &'static str) {
        self.app.update(|window, cx| window.click(id, cx));
    }

    fn wait_for_dialog(&mut self, is_there: bool) {
        self.app
            .wait(|window, cx| window.has_active_dialog(cx) == is_there);
    }

    /// Waits until the server says so.
    #[track_caller]
    fn wait_for(&mut self, sql: &str) {
        for _ in 0..500 {
            if self.sql(sql).as_deref() == Some("t") {
                return;
            }
            self.app.update(|_, _| ());
            self.app.pass(Duration::from_millis(50));
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("never became true: {sql}");
    }
}

#[gpui_kit::test]
fn reads_only_while_somebody_looks(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    let id = setup.id;
    let tab = setup.open(Section::Dashboard);
    let moments = |setup: &mut Setup| {
        let tab = tab.clone();
        setup
            .app
            .update(|_, cx| tab.read(cx).dashboard.read(cx).moments())
    };
    let shown = tab.clone();
    setup
        .app
        .wait(move |_, cx| shown.read(cx).dashboard.read(cx).moments() >= 3);

    setup.app.update(|window, cx| {
        query::open("select 1", Some(id), window, cx);
    });
    // What is on its way still arrives, however slow the server is.
    let settle = |setup: &mut Setup| {
        let mut logged = 0;
        while std::mem::replace(&mut logged, setup.log().len()) != logged {
            for _ in 0..20 {
                setup.app.pass(Duration::from_secs(3));
                setup.app.update(|_, _| ());
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    };
    settle(&mut setup);
    let (before, logged) = (moments(&mut setup), setup.log().len());
    for _ in 0..20 {
        setup.app.pass(Duration::from_secs(3));
        setup.app.update(|_, _| ());
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(moments(&mut setup), before);
    assert_eq!(setup.log().len(), logged);
}

#[gpui_kit::test]
fn f5_reads_what_is_in_front(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    let tab = setup.open(Section::Maintenance);
    setup.wait_for_more_reads(0);
    let before = setup.reads();
    setup.app.press("f5");
    setup.wait_for_more_reads(before);
    // Also while typing in a field, which has a context of its own.
    setup.app.update(|window, cx| {
        let search = tab.read(cx).maintenance.read(cx).search.clone();
        search.update(cx, |search, cx| search.focus(window, cx));
    });
    let before = setup.reads();
    setup.app.press("f5");
    setup.wait_for_more_reads(before);
}

#[gpui_kit::test]
fn statements_and_sessions_end_after_a_question(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    let id = setup.id;
    let editor = setup.app.update(|window, cx| {
        let editor = query::open("select pg_sleep(30)", Some(id), window, cx);
        editor.update(cx, QueryEditor::run);
        editor
    });
    let tab = setup.open(Section::Sessions);
    let find = |tab: &Entity<Administration>, cx: &gpui_kit::App| -> Option<ServerSession> {
        let activity = tab.read(cx).activity.read(cx).activity();
        let sleeping =
            |session: &&ServerSession| session.statement.as_deref() == Some("select pg_sleep(30)");
        activity.sessions.iter().find(sleeping).cloned()
    };
    let shown = tab.clone();
    setup.app.wait(move |_, cx| find(&shown, cx).is_some());
    let session = setup.app.update(|_, cx| find(&tab, cx).unwrap());
    let pid = session.id;
    type Act = fn(&Entity<Server>, ServerSession, &mut gpui_kit::Window, &mut gpui_kit::App);
    let ask = |setup: &mut Setup, act: Act| {
        setup.app.update(|window, cx| {
            let server = tab.read(cx).server.clone();
            act(&server, session.clone(), window, cx);
        });
        setup.wait_for_dialog(true);
    };
    let is = |what: &str| {
        format!("select exists(select from pg_stat_activity where pid = {pid} and {what})")
    };

    ask(&mut setup, activity::cancel);
    setup.app.press("escape");
    setup.wait_for_dialog(false);
    assert_eq!(setup.sql(&is("state = 'active'")).as_deref(), Some("t"));

    ask(&mut setup, activity::cancel);
    setup.click("ok");
    let running = editor.clone();
    setup
        .app
        .wait(move |_, cx| !running.read(cx).is_running(cx));
    setup.wait_for(&is("state = 'idle'"));

    ask(&mut setup, activity::end);
    setup.click("ok");
    setup.wait_for(&format!(
        "select not exists(select from pg_stat_activity where pid = {pid})"
    ));
}

/// Neither the preview, the question, the log, nor the server gets to see it.
#[gpui_kit::test]
fn a_password_is_never_shown(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start_as(Environment::Production, cx) else {
        return;
    };
    setup.sql("drop role if exists app_secret");
    let tab = setup.open(Section::Roles);
    let read = tab.clone();
    setup
        .app
        .wait(move |_, cx| !read.read(cx).roles.read(cx).roles.roles.is_empty());
    setup.app.update(|window, cx| {
        let roles = tab.read(cx).roles.clone();
        roles.update(cx, |roles, cx| roles.edit(true, window, cx));
    });
    setup.wait_for_dialog(true);
    for text in ["app_secret", "Tr0ub4dor", "Tr0ub4dor"] {
        setup.app.input(text);
        setup.app.press("tab");
    }
    setup.click("ok");
    // Production is asked about first.
    let there = "select exists(select from pg_roles where rolname = 'app_secret')";
    for _ in 0..50 {
        setup.app.update(|_, _| ());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(setup.sql(there).as_deref(), Some("f"));
    setup.wait_for_dialog(true);
    setup.click("run-anyway");
    setup.wait_for(there);
    let log = setup.log();
    let hash = "select rolpassword like 'SCRAM-SHA-256$%' from pg_authid
        where rolname = 'app_secret'";
    assert_eq!(setup.sql(hash).as_deref(), Some("t"));

    let created: Vec<_> = log
        .iter()
        .filter(|entry| entry.sql.contains("create role"))
        .collect();
    assert_eq!(created.len(), 1, "{created:?}");
    for entry in &log {
        assert!(!entry.sql.contains("Tr0ub4dor") && !entry.sql.contains("SCRAM-SHA-256$"));
    }
    setup.sql("drop role app_secret");
}

#[gpui_kit::test]
fn an_object_goes_first_for_every_role(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    setup.sql("drop table if exists app_pinned; create table app_pinned (id int)");
    setup.sql("drop role if exists app_reader; create role app_reader");
    let id = setup.id;
    let object = ObjectRef::new(
        ObjectKind::Relation(RelationKind::Table),
        ObjectName::new("public", "app_pinned"),
    );
    let node = TreeNode::Object {
        connection: id,
        object,
    };
    setup.app.update(|window, cx| {
        let actions = crate::registry().tree_actions;
        let action = actions.iter().find(|action| action.title == "Privileges");
        let action = action.unwrap();
        assert!((action.applies)(&node, cx));
        (action.run)(&node, window, cx);
    });
    let tab = setup
        .app
        .update(|_, cx| shell::active::<Administration>(cx).unwrap());
    let read = tab.clone();
    setup
        .app
        .wait(move |_, cx| !read.read(cx).roles.read(cx).roles.roles.is_empty());
    setup.app.update(|window, cx| {
        let role = Grantee::Role("app_reader".into());
        tab.update(cx, |tab, cx| tab.show_role(role, window, cx));
    });
    let privileges = setup
        .app
        .update(|_, cx| tab.read(cx).roles.read(cx).privileges.clone());
    let shown = privileges.clone();
    setup.app.wait(move |_, cx| {
        let first = shown.read(cx).first();
        first.is_some_and(|object| object.title() == "public.app_pinned")
            && shown.read(cx).grantee() == Some(&Grantee::Role("app_reader".into()))
    });
    setup.app.update(|_, cx| {
        privileges.update(cx, |privileges, cx| {
            privileges.toggle(0, "SELECT", false, cx);
            assert!(privileges.has_changes());
            privileges.apply(cx);
        });
    });
    setup.wait_for("select has_table_privilege('app_reader', 'app_pinned', 'select')");
    let applied = privileges.clone();
    setup.app.wait(move |_, cx| !applied.read(cx).has_changes());
    setup.sql("drop table app_pinned; drop role app_reader");
}

#[gpui_kit::test]
fn maintenance_runs_as_a_job(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    setup.sql(
        "drop table if exists app_dusty; create table app_dusty as select generate_series(1, 9) n",
    );
    let id = setup.id;
    setup.open(Section::Maintenance);
    setup.wait_for_more_reads(0);
    let before = setup.reads();
    setup.app.update(|window, cx| {
        let target = MaintenanceTarget::Table(ObjectName::new("public", "app_dusty"));
        let task = MaintenanceTask::Analyze;
        maintenance::ask(id, task, Some(target), window, cx);
    });
    setup.wait_for_dialog(true);
    setup.click("ok");
    setup.wait_for("select reltuples = 9 from pg_class where relname = 'app_dusty'");
    let jobs = setup.app.update(|_, cx| State::global(cx).jobs.clone());
    setup
        .app
        .wait(move |_, cx| jobs.read(cx).running().is_empty());
    let log = setup.log();
    let analyzed = log.iter().find(|entry| entry.sql.starts_with("analyze"));
    assert_eq!(analyzed.unwrap().origin, Origin::User);
    setup.wait_for_more_reads(before);
    setup.sql("drop table app_dusty");
}

fn explain(setup: &mut Setup, sql: &str, analyze: bool) -> Entity<QueryEditor> {
    let id = setup.id;
    setup.app.update(|window, cx| {
        let editor = query::open(sql, Some(id), window, cx);
        editor.update(cx, |editor, cx| editor.explain(analyze, cx));
        editor
    })
}

fn wait_for_plan(setup: &mut Setup) -> Entity<PlanView> {
    setup
        .app
        .wait(|_, cx| shell::active::<PlanView>(cx).is_some());
    setup
        .app
        .update(|_, cx| shell::active::<PlanView>(cx).unwrap())
}

#[gpui_kit::test]
fn a_measured_change_is_undone(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    setup.sql(
        "drop table if exists app_kept; create table app_kept as select n, n % 7 as seven
         from generate_series(1, 200000) n; analyze app_kept",
    );
    let left = "select count(*) = 200000 from app_kept";

    // Nothing runs without a yes.
    let editor = explain(&mut setup, "delete from app_kept where n = 5", true);
    setup.wait_for_dialog(true);
    setup.app.press("escape");
    let idle = editor.clone();
    setup.app.wait(move |_, cx| !idle.read(cx).is_busy(cx));
    assert!(
        setup
            .app
            .update(|_, cx| shell::active::<PlanView>(cx).is_none())
    );

    let run = |setup: &mut Setup, editor: &Entity<QueryEditor>| {
        let editor = editor.clone();
        setup.app.update(|_, cx| {
            editor.update(cx, |editor, cx| editor.explain(true, cx));
        });
        setup.wait_for_dialog(true);
        setup.click("roll-back");
    };
    run(&mut setup, &editor);
    let plan = wait_for_plan(&mut setup);
    setup.app.update(|_, cx| {
        let explained = plan.read(cx).explained().unwrap();
        assert!(
            explained
                .plan
                .nodes
                .iter()
                .any(|node| node.actual.is_some())
        );
        let tips: Vec<_> = explained.tips.iter().map(|tip| &tip.kind).collect();
        assert!(
            tips.iter()
                .any(|kind| matches!(kind, TipKind::MissingIndex)),
            "{tips:?}"
        );
    });
    assert_eq!(setup.sql(left).as_deref(), Some("t"));

    // In a transaction of the user's, only this one statement is undone.
    setup.sql("create table if not exists app_other (n int); truncate app_other");
    let editor = explain(&mut setup, "select 1", false);
    let _ = wait_for_plan(&mut setup);
    let set = |setup: &mut Setup, sql: &'static str| {
        let editor = editor.clone();
        setup.app.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                let state = editor.editor.clone();
                state.update(cx, |state, cx| state.set_value(sql, window, cx));
            });
        });
    };
    set(&mut setup, "begin; insert into app_other values (1)");
    setup
        .app
        .update(|_, cx| editor.update(cx, |editor, cx| editor.run_part(query::What::All, cx)));
    let open = editor.clone();
    setup.app.wait(move |_, cx| {
        let editor = open.read(cx);
        !editor.is_busy(cx) && editor.open_transaction() == TransactionState::Open
    });
    set(&mut setup, "delete from app_kept");
    let plans = setup.log().len();
    run(&mut setup, &editor);
    let idle = editor.clone();
    setup.app.wait(move |_, cx| !idle.read(cx).is_busy(cx));
    let log = setup.log();
    let undone = log[plans..]
        .iter()
        .any(|entry| entry.sql.starts_with("rollback to savepoint"));
    assert!(undone);
    setup.app.update(|_, cx| {
        assert_eq!(editor.read(cx).open_transaction(), TransactionState::Open);
    });
    set(&mut setup, "commit");
    setup
        .app
        .update(|_, cx| editor.update(cx, |editor, cx| editor.run_part(query::What::All, cx)));
    let idle = editor.clone();
    setup.app.wait(move |_, cx| {
        let editor = idle.read(cx);
        !editor.is_busy(cx) && editor.open_transaction() == TransactionState::None
    });
    assert_eq!(setup.sql(left).as_deref(), Some("t"));
    assert_eq!(
        setup.sql("select count(*) from app_other").as_deref(),
        Some("1")
    );
    setup.sql("drop table app_kept, app_other");
}

/// Cancelling must not leave the transaction open, with its locks.
#[gpui_kit::test]
fn a_cancelled_measurement_is_undone(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    setup.sql("drop table if exists app_slow; create table app_slow as select 1 as n");
    let sql = "update app_slow set n = 2 from pg_sleep(30)";
    let editor = explain(&mut setup, sql, true);
    setup.wait_for_dialog(true);
    setup.click("roll-back");
    let running = "select exists(select from pg_stat_activity
        where state = 'active' and query like '%update app_slow%' and pid <> pg_backend_pid())";
    setup.wait_for(running);
    setup
        .app
        .update(|window, cx| commands::run("query.cancel", window, cx));
    let idle = editor.clone();
    setup.app.wait(move |_, cx| !idle.read(cx).is_busy(cx));
    setup.wait_for(
        "select not exists(select from pg_stat_activity
         where xact_start is not null and pid <> pg_backend_pid() and query like '%app_slow%')",
    );
    assert_eq!(setup.sql("select n from app_slow").as_deref(), Some("1"));
    setup.sql("drop table app_slow");
}

#[gpui_kit::test]
fn a_value_leads_to_its_row(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    setup.sql(
        "drop schema if exists app_find cascade; create schema app_find;
         create table app_find.a (id int primary key, note text);
         insert into app_find.a select n, 'row ' || n from generate_series(1, 300) n;
         create table app_find.b (n int);
         create table app_find.c (note text); insert into app_find.c values ('Row 77 again')",
    );
    let id = setup.id;
    let place = Some(ObjectName::new("app_find", ""));
    setup
        .app
        .update(|window, cx| value_search::open(id, place, window, cx));
    let view = setup
        .app
        .update(|_, cx| shell::active::<value_search::SearchView>(cx).unwrap());
    let ready = view.clone();
    setup.app.wait(move |_, cx| ready.read(cx).is_ready());
    setup.app.update(|window, cx| {
        view.update(cx, |view, cx| view.look_for("row 77", window, cx));
    });
    let ready = view.clone();
    setup.app.wait(move |_, cx| ready.read(cx).is_ready());
    let hits = setup.app.update(|_, cx| view.read(cx).hits().to_vec());
    let mut found: Vec<_> = hits.iter().map(|hit| hit.table.to_string()).collect();
    found.sort();
    assert_eq!(found, ["app_find.a", "app_find.c"]);

    let hit = hits.iter().find(|hit| hit.table.name == "a").unwrap();
    setup
        .app
        .update(|window, cx| value_search::open_row(id, hit, window, cx));
    setup.app.wait(|_, cx| {
        let Some(table) = shell::active::<crate::features::table_data::TableData>(cx) else {
            return false;
        };
        let results = table.read(cx).results.read(cx);
        let rows = results.grid.read(cx).snapshot(cx);
        rows.rows() == 1
    });
    // The search only reads.
    let log = setup.log();
    let searched = log.iter().filter(|entry| entry.sql.contains("row 77"));
    assert!(searched.count() >= 2);
    setup.sql("drop schema app_find cascade");
}

/// The same views on MySQL and MariaDB, from the servers of
/// `scripts/test-admin up mysql`.
fn looks_after_mysql(which: usize, cx: &mut TestAppContext) {
    let Ok(urls) = std::env::var("OTTERBASE_TEST_ADMIN_MYSQL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_ADMIN_MYSQL is not set");
        return;
    };
    let url = urls.split_whitespace().nth(which).unwrap();
    let is_maria = url.starts_with("mariadb");
    let Some(mut setup) = Setup::start_at(url, Environment::default(), cx) else {
        return;
    };
    let id = setup.id;
    setup.sql("drop database if exists app_admin");
    setup.sql("create database app_admin");
    setup.sql("use app_admin");
    setup.sql("create table kept (id int primary key, n int)");
    setup.sql("insert into kept values (1, 1), (2, 2)");
    setup.sql("create table old (id int primary key) engine = MyISAM");
    setup.sql("insert into old values (1), (2)");

    for section in [
        Section::Dashboard,
        Section::Locks,
        Section::Statements,
        Section::Maintenance,
    ] {
        let tab = setup.open(section);
        setup.app.pass(Duration::from_secs(3));
        for _ in 0..10 {
            setup.app.update(|_, _| ());
            std::thread::sleep(Duration::from_millis(20));
        }
        let problem = setup.app.update(|_, cx| {
            let problem = tab.read(cx).server.read(cx).problem();
            problem.map(|problem| problem.to_string())
        });
        assert_eq!(problem, None);
    }

    // A statement is stopped, and then the session.
    let editor = setup.app.update(|window, cx| {
        let editor = query::open("select sleep(30)", Some(id), window, cx);
        editor.update(cx, QueryEditor::run);
        editor
    });
    let tab = setup.open(Section::Sessions);
    let find = |tab: &Entity<Administration>, cx: &gpui_kit::App| {
        let activity = tab.read(cx).activity.read(cx).activity();
        let sleeping =
            |session: &&ServerSession| session.statement.as_deref() == Some("select sleep(30)");
        activity.sessions.iter().find(sleeping).cloned()
    };
    let shown = tab.clone();
    setup.app.wait(move |_, cx| find(&shown, cx).is_some());
    let session = setup.app.update(|_, cx| find(&tab, cx).unwrap());
    let there = format!(
        "from information_schema.processlist where id = {}",
        session.id
    );
    setup.app.update(|window, cx| {
        let server = tab.read(cx).server.clone();
        activity::cancel(&server, session.clone(), window, cx);
    });
    setup.wait_for_dialog(true);
    setup.click("ok");
    let running = editor.clone();
    setup
        .app
        .wait(move |_, cx| !running.read(cx).is_running(cx));
    setup.wait_for(&format!("select if(count(*) = 1, 't', 'f') {there}"));
    setup.app.update(|window, cx| {
        let server = tab.read(cx).server.clone();
        activity::end(&server, session, window, cx);
    });
    setup.wait_for_dialog(true);
    setup.click("ok");
    setup.wait_for(&format!("select if(count(*) = 0, 't', 'f') {there}"));

    // Tables are looked after in a job.
    setup.app.update(|window, cx| {
        let target = MaintenanceTarget::Table(ObjectName::new("app_admin", "old"));
        maintenance::ask(id, MaintenanceTask::Repair, Some(target), window, cx);
    });
    setup.wait_for_dialog(true);
    setup.click("ok");
    let jobs = setup.app.update(|_, cx| State::global(cx).jobs.clone());
    setup
        .app
        .wait(move |_, cx| jobs.read(cx).running().is_empty());
    let log = setup.log();
    let repaired = log.iter().find(|entry| entry.sql.starts_with("repair"));
    assert_eq!(repaired.unwrap().origin, Origin::User);

    // Changes that are measured don't stay, and what can't be undone is only
    // offered as such.
    let measured = "insert into app_admin.kept select id + 10, n from app_admin.kept";
    let _ = explain(&mut setup, measured, true);
    setup.wait_for_dialog(true);
    setup.click("roll-back");
    let plan = wait_for_plan(&mut setup);
    assert!(
        setup
            .app
            .update(|_, cx| plan.read(cx).explained().unwrap().plan.analyzed)
    );
    let count = "select count(*) from app_admin.kept";
    assert_eq!(setup.sql(count).as_deref(), Some("2"));
    if is_maria {
        let _ = explain(&mut setup, "delete from app_admin.old", true);
        setup.wait_for_dialog(true);
        let can_roll_back = setup
            .app
            .update(|window, _| !window.find_all("roll-back").is_empty());
        assert!(!can_roll_back);
        setup.app.press("escape");
        setup.wait_for_dialog(false);
    }
    let count = "select count(*) from app_admin.old";
    assert_eq!(setup.sql(count).as_deref(), Some("2"));
    setup.sql("drop database app_admin");
}

#[gpui_kit::test]
fn looks_after_mysql_8(cx: &mut TestAppContext) {
    looks_after_mysql(0, cx);
}

#[gpui_kit::test]
fn looks_after_mariadb(cx: &mut TestAppContext) {
    looks_after_mysql(1, cx);
}

fn accounts_of_mysql(which: usize, cx: &mut TestAppContext) {
    let Ok(urls) = std::env::var("OTTERBASE_TEST_ADMIN_MYSQL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_ADMIN_MYSQL is not set");
        return;
    };
    let url = urls.split_whitespace().nth(which).unwrap();
    let Some(mut setup) = Setup::start_at(url, Environment::Production, cx) else {
        return;
    };
    setup.sql("drop database if exists app_acc");
    setup.sql("create database app_acc");
    setup.sql("create table app_acc.t (a int)");
    setup.sql("drop user if exists app_secret");
    let tab = setup.open(Section::Roles);
    let read = tab.clone();
    setup
        .app
        .wait(move |_, cx| !read.read(cx).roles.read(cx).roles.roles.is_empty());
    setup.app.update(|window, cx| {
        let roles = tab.read(cx).roles.clone();
        roles.update(cx, |roles, cx| roles.edit(true, window, cx));
    });
    setup.wait_for_dialog(true);
    for text in ["app_secret", "Tr0ub4dor", "Tr0ub4dor"] {
        setup.app.input(text);
        setup.app.press("tab");
    }
    setup.click("ok");
    let count = "select if(count(*) = 1, 't', 'f') from mysql.user where user = 'app_secret'";
    for _ in 0..50 {
        setup.app.update(|_, _| ());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(setup.sql(count).as_deref(), Some("f"));
    setup.wait_for_dialog(true);
    setup.click("run-anyway");
    setup.wait_for(count);
    let hash = "select authentication_string from mysql.user where user = 'app_secret'";
    let hash = setup.sql(hash).unwrap();
    assert!(hash.len() > 40);
    let log = setup.log();
    assert!(log.iter().any(|entry| entry.sql.contains("create user")));
    for entry in &log {
        assert!(!entry.sql.contains("Tr0ub4dor") && !entry.sql.contains(&hash));
    }

    // An object goes first, and is named as grants need it.
    let node = TreeNode::Object {
        connection: setup.id,
        object: ObjectRef::schema("app_acc"),
    };
    setup.app.update(|window, cx| {
        let actions = crate::registry().tree_actions;
        let action = actions.iter().find(|action| action.title == "Privileges");
        let action = action.unwrap();
        assert!((action.applies)(&node, cx));
        (action.run)(&node, window, cx);
    });
    let grantee = Grantee::Role("app_secret@%".into());
    setup.app.update(|window, cx| {
        tab.update(cx, |tab, cx| tab.show_role(grantee.clone(), window, cx));
    });
    let privileges = setup
        .app
        .update(|_, cx| tab.read(cx).roles.read(cx).privileges.clone());
    let shown = privileges.clone();
    setup.app.wait(move |_, cx| {
        let first = shown.read(cx).first();
        first.is_some_and(|object| object.title() == "app_acc")
            && shown.read(cx).grantee() == Some(&grantee)
            && shown.read(cx).has_read()
    });
    setup.app.update(|_, cx| {
        privileges.update(cx, |privileges, cx| {
            privileges.toggle_named("app_acc", "SELECT", cx);
            privileges.toggle_named("every database", "PROCESS", cx);
            assert!(privileges.has_changes());
            privileges.apply(cx);
        });
    });
    setup.wait_for_dialog(true);
    setup.click("run-anyway");
    let on = |table: &str, what: &str| {
        format!(
            "select if(count(*) = 1, 't', 'f') from information_schema.{table}
            where grantee = '\\'app_secret\\'@\\'%\\'' and privilege_type = '{what}'"
        )
    };
    setup.wait_for(&on("schema_privileges", "SELECT"));
    setup.wait_for(&on("user_privileges", "PROCESS"));
    let applied = privileges.clone();
    setup.app.wait(move |_, cx| !applied.read(cx).has_changes());
    setup.sql("drop database app_acc");
    setup.sql("drop user app_secret");
}

#[gpui_kit::test]
fn accounts_of_mysql_8(cx: &mut TestAppContext) {
    accounts_of_mysql(0, cx);
}

#[gpui_kit::test]
fn accounts_of_mariadb(cx: &mut TestAppContext) {
    accounts_of_mysql(1, cx);
}

#[gpui_kit::test]
fn the_waiting_are_a_view_of_the_sessions(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    // Whoever saved a tab with the locks gets it back, under the same tab.
    assert_eq!(Section::Locks.tab(), Section::Sessions);
    let tab = setup.open(Section::Locks);
    let section = |setup: &mut Setup| setup.app.update(|_, cx| tab.read(cx).section);
    assert_eq!(section(&mut setup), Section::Locks);
    // Until then, the page only says that it connects.
    let page = tab.clone();
    setup
        .app
        .wait(move |_, cx| page.read(cx).server.read(cx).link().is_some());
    setup.app.click_label_in("sessions-view", "All");
    assert_eq!(section(&mut setup), Section::Sessions);
    setup.app.click_label_in("sections", "Maintenance");
    assert_eq!(section(&mut setup), Section::Maintenance);
    setup.app.click_label_in("sections", "Sessions");
    assert_eq!(section(&mut setup), Section::Sessions);
    let tabs = setup.app.update(|_, cx| shell::contents(cx).len());
    assert_eq!(tabs, 1);
}

#[gpui_kit::test]
fn sizes_are_a_part_of_maintenance(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    let tab = setup.open(Section::Maintenance);
    setup.wait_for_more_reads(0);
    assert!(
        setup
            .app
            .update(|window, _| window.try_find_by_label("Pebbles").is_none())
    );
    setup.app.click_label_in("maintenance-view", "Sizes");
    setup
        .app
        .wait(|window, _| window.try_find_by_label("Pebbles").is_some());
    // It is still the same page, and comes back as it was.
    let tabs = setup.app.update(|_, cx| shell::contents(cx).len());
    assert_eq!(tabs, 1);
    assert_eq!(
        setup.app.update(|_, cx| tab.read(cx).section),
        Section::Maintenance
    );
    setup.app.click_label_in("maintenance-view", "Tables");
    setup
        .app
        .wait(|window, _| window.try_find_by_label("Pebbles").is_none());
}

#[gpui_kit::test]
fn a_menu_says_which_sessions_are_listed(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    let tab = setup.open(Section::Sessions);
    let activity = setup.app.update(|_, cx| tab.read(cx).activity.clone());
    let list = activity.clone();
    setup
        .app
        .wait(move |_, cx| list.read(cx).table.count(cx) > 0);
    let has_server = |setup: &mut Setup| {
        setup.app.update(|_, cx| {
            let view = activity.read(cx);
            view.table.count(cx) == view.activity.sessions.len()
        })
    };
    assert!(!has_server(&mut setup));
    setup.app.click_label("Clients");
    setup.app.click_label("With server processes");
    assert!(has_server(&mut setup));
    // The button says what is chosen.
    setup.app.click_label("Clients and server");
    setup.app.click_label("Only busy ones");
    assert!(!has_server(&mut setup));
    setup.app.click_label("Busy ones");
    setup.app.click_label("With server processes");
    setup.app.click_label("Busy clients");
}

#[gpui_kit::test]
fn chosen_tables_are_looked_after_together(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start(cx) else {
        return;
    };
    for name in ["app_first", "app_second"] {
        setup.sql(&format!(
            "drop table if exists {name}; create table {name} as select generate_series(1, 9) n"
        ));
    }
    let names = ["app_first", "app_second"].map(|name| ObjectName::new("public", name));
    let target = MaintenanceTarget::Tables(names.to_vec());
    let task = MaintenanceTask::Analyze;
    let id = setup.id;
    // This server takes one table at a time.
    let statements = setup
        .app
        .update(|_, cx| maintenance::statements(id, &task, Some(&target), cx));
    assert_eq!(statements.len(), 2);
    setup
        .app
        .update(|window, cx| maintenance::ask(id, task, Some(target), window, cx));
    setup.wait_for_dialog(true);
    setup.click("ok");
    setup.wait_for(
        "select count(*) = 2 from pg_class where relname in ('app_first', 'app_second') \
         and reltuples = 9",
    );
    setup.sql("drop table app_first, app_second");
}
