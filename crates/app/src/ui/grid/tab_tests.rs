//! Changed rows in the results of query tabs, and what happens to them when
//! something else goes on in the tab, or when it closes.

use gpui_kit::{
    Entity, Focusable as _, TestAppContext, component::WindowExt as _, test::TestWindowExt as _,
};
use otterbase_core::{ConnectionProfile, Environment, TransactionState, parse_url};

use super::{
    CopyAs, GridView,
    tests::{PEOPLE, Tester, start, table},
};
use crate::{features::query::QueryEditor, guard, shell, state::State};

const ROWS: &str = "select * from $.t order by id";
/// More than fit into a page.
const MANY: &str = "create table t (id int primary key, n int);
    insert into t select n, n from generate_series(1, 25000) n;
    create table few as select * from t limit 3; alter table few add primary key (id)";

impl Tester {
    /// Runs SQL in the query tab in front, until the server has nothing to do.
    fn run(&mut self, sql: &str) {
        let editor = self.editor();
        self.app
            .update(|_, cx| editor.update(cx, |editor, cx| editor.run_sql(sql.into(), cx)));
        self.app.wait(|_, cx| !editor.read(cx).is_busy(cx));
    }

    fn views(&mut self) -> Vec<Entity<GridView>> {
        let editor = self.editor();
        self.app.update(|_, cx| {
            let views = editor.read(cx).outcome.read(cx).views();
            views
                .iter()
                .map(|view| view.read(cx).grid.clone())
                .collect()
        })
    }

    fn commit_by_hand(&mut self, by_hand: bool) {
        let editor = self.editor();
        self.app.update(|_, cx| {
            editor.update(cx, |editor, cx| editor.commit_by_hand(by_hand, cx));
        });
    }

    fn transaction(&mut self) -> TransactionState {
        let editor = self.editor();
        self.app.update(|_, cx| editor.read(cx).open_transaction())
    }

    /// From now on, this is a production server.
    fn go_live(&mut self) {
        let id = self.connection;
        self.app.update(|_, cx| {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| {
                let mut profile = connections.profile(id).unwrap().clone();
                profile.name = "Live".into();
                profile.environment = Environment::Production;
                connections.save(profile, cx);
            });
        });
    }

    /// The updates and deletes that were sent on this connection.
    fn sent(&mut self) -> Vec<String> {
        let id = self.connection;
        let entries = self
            .app
            .update(|_, cx| State::global(cx).core.log().recent());
        let entries = entries.iter().filter(|entry| {
            let is_change = ["update", "delete", "begin"]
                .iter()
                .any(|word| entry.sql.starts_with(word));
            entry.profile == Some(id) && is_change
        });
        entries.map(|entry| entry.sql.clone()).collect()
    }

    fn is_asked(&mut self) -> bool {
        self.app.update(|window, cx| window.has_active_dialog(cx))
    }

    /// Saves and waits for the question.
    fn save_and_ask(&mut self) {
        self.act(|view, window, cx| view.save(window, cx));
        self.app.wait(|window, cx| window.has_active_dialog(cx));
    }

    /// The server hangs up, and the app comes back by itself.
    fn lose_connection(&mut self) {
        let id = self.connection;
        let connection = self.app.update(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            connections.connection(id).unwrap().clone()
        });
        // Its last answer never comes.
        let kill = "select pg_terminate_backend(pg_backend_pid())";
        let query = connection.metadata().execute(kill, 1);
        self.app.wait(|_, _| connection.metadata().is_closed());
        drop(query);
        self.app.wait(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            let open = connections.connection(id);
            open.is_some_and(|open| !open.metadata().is_closed())
        });
    }

    fn unkept(&mut self) -> String {
        self.app.update(|_, cx| shell::unkept(cx).join("\n"))
    }

    fn is_empty(&mut self) -> bool {
        self.app
            .update(|_, cx| shell::documents(cx).read(cx).is_empty())
    }

    /// Quitting and closing the tab both have to ask, and Escape means no.
    fn asks(&mut self) {
        for keys in ["ctrl-q", "ctrl-w"] {
            self.app.press(keys);
            assert!(
                self.app.update(|window, cx| window.has_active_dialog(cx)),
                "{keys}"
            );
            self.app.press("escape");
            assert!(!self.app.update(|window, cx| window.has_active_dialog(cx)));
            assert!(!self.is_empty());
        }
    }

    /// Closes the tab, although something gets lost.
    fn close(&mut self) {
        let editor = self.editor().entity_id();
        self.app.press("ctrl-w");
        self.app.update(|window, cx| window.click("ok", cx));
        let in_front = self.app.update(|_, cx| shell::active::<QueryEditor>(cx));
        assert!(in_front.is_none_or(|other| other.entity_id() != editor));
    }
}

#[gpui_kit::test]
fn changed_rows_of_a_table_are_asked_about(cx: &mut TestAppContext) {
    let Some(mut t) = table("grid_ask_table", PEOPLE, cx) else {
        return;
    };
    assert_eq!(t.unkept(), "");
    t.set(0, 1, "x");
    assert_eq!(t.unkept(), "“t” has changed rows that aren't saved.");
    t.asks();
    assert!(t.act(|view, _, cx| view.has_changes(cx)));
    t.save();
    assert_eq!(t.unkept(), "");
    t.app.press("ctrl-w");
    assert!(t.is_empty());
}

#[gpui_kit::test]
fn changed_rows_are_asked_about_in_every_group(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_ask_split", PEOPLE, cx) else {
        return;
    };
    t.query(ROWS);
    t.set(0, 1, "query");
    let query = t.view.clone();
    t.open_table("t");
    t.set(0, 1, "table");
    // Moving a tab closes nothing and loses nothing.
    t.app.press("ctrl-\\");
    let groups = |t: &mut Tester| t.app.update(|_, cx| shell::shown_contents(cx).len());
    assert_eq!(groups(&mut t), 2);
    assert!(!t.is_asked());
    assert_eq!(t.unkept().lines().count(), 2);
    // Commands work on the rows of the group that the user is in.
    t.app.press("ctrl-alt-pagedown");
    t.app.update(|_, _| {});
    let current = t.app.update(|_, cx| super::current(cx));
    assert!(current.is_none_or(|current| current == query));
    t.app.update(|window, cx| {
        let rows = query.read(cx).table.focus_handle(cx);
        rows.focus(window, cx);
    });
    t.app
        .wait(|_, cx| super::current(cx).as_ref() == Some(&query));
    // Each asks for itself, also as the last tab of its group.
    t.app.press("ctrl-w");
    assert!(t.is_asked());
    t.app.update(|window, cx| window.click("ok", cx));
    assert_eq!(groups(&mut t), 1);
    assert_eq!(t.unkept(), "“t” has changed rows that aren't saved.");
    t.app.press("ctrl-w");
    assert!(t.is_asked());
    t.app.press("escape");
    assert!(t.act(|view, _, cx| view.has_changes(cx)));
}

#[gpui_kit::test]
fn changed_rows_and_transactions_of_queries_are_asked_about(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_ask_query", PEOPLE, cx) else {
        return;
    };
    // Only rows.
    t.query(ROWS);
    assert_eq!(t.unkept(), "");
    t.set(0, 1, "x");
    assert!(t.unkept().ends_with("has changed rows that aren't saved."));
    t.asks();
    // Both. A new result doesn't push the changed one out.
    t.run("begin");
    let both = t.unkept();
    assert!(
        both.contains("changed rows") && both.contains("open transaction"),
        "{both}"
    );
    t.asks();
    // Only the transaction, which the rows are part of now.
    t.save();
    assert_eq!(t.problem(), "");
    assert!(t.status().contains("once you commit"), "{}", t.status());
    let open = t.unkept();
    assert!(
        !open.contains("rows") && open.contains("open transaction"),
        "{open}"
    );
    t.asks();
    // Nothing.
    t.run("commit");
    assert_eq!(t.unkept(), "");
    assert_eq!(t.sql("select name from t where id = 1"), [Some("x".into())]);

    // Closing in spite of both loses both.
    t.query(ROWS);
    t.run("begin; update grid_ask_query.t set name = 'lost' where id = 2");
    t.set(0, 1, "lost");
    t.close();
    assert_eq!(
        t.sql("select name from t where id < 3 order by id"),
        [Some("x".into()), Some("Bob".into())]
    );
}

#[gpui_kit::test]
fn rows_saved_by_hand_wait_for_the_commit(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_by_hand", PEOPLE, cx) else {
        return;
    };
    t.query(ROWS);
    t.commit_by_hand(true);
    t.set(0, 1, "x");
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(t.transaction(), TransactionState::Open);
    assert!(t.unkept().contains("open transaction"));
    let name = "select name from t where id = 1";
    assert_eq!(t.sql(name), [Some("Ada".into())]);
    t.run("rollback");
    assert_eq!(t.transaction(), TransactionState::None);
    // The rows still say otherwise, and saving notices that.
    t.set(0, 1, "y");
    t.save();
    assert_eq!(t.status(), "Nothing was saved.");
    assert_eq!(t.transaction(), TransactionState::None);
    t.act(|view, _, cx| view.resolve(true, cx));
    t.commit_by_hand(false);
    t.save();
    assert_eq!(t.sql(name), [Some("y".into())]);
    assert_eq!(t.unkept(), "");
}

#[gpui_kit::test]
fn saving_ends_a_query_that_waits(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_paused", MANY, cx) else {
        return;
    };
    t.query(ROWS);
    assert!(t.status().contains("Scroll down"), "{}", t.status());
    t.set(0, 1, "-1");
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(t.cells()[0], "1|-1");
    assert_eq!(t.sql("select n from t where id = 1"), [Some("-1".into())]);

    // The same with a result that isn't the one that waits.
    t.query("select * from $.t where id < 3 order by id");
    t.run("select * from grid_paused.t order by id");
    assert_eq!(t.titles().len(), 1);
    t.query("select * from $.t where id < 3 order by id");
    t.set(0, 1, "-2");
    t.run("select * from grid_paused.t order by id");
    assert_eq!(t.titles().len(), 2);
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(t.sql("select n from t where id = 1"), [Some("-2".into())]);
}

#[gpui_kit::test]
fn changing_the_connection_ends_the_transaction(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_let_go", PEOPLE, cx) else {
        return;
    };
    t.query(ROWS);
    t.run(
        "begin; update grid_let_go.t set name = 'lost' where id = 2; select * from grid_let_go.t",
    );
    t.view = t.views().pop().unwrap();
    t.app.wait(|_, cx| t.view.read(cx).is_resolved());
    t.set(0, 1, "x");
    let url = std::env::var("OTTERBASE_TEST_URL").unwrap();
    let other = ConnectionProfile::new(parse_url(&url).unwrap().0);
    let (id, editor) = (other.id, t.editor());
    t.app.update(|_, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.save(other, cx));
        editor.update(cx, |editor, cx| editor.change_connection(id, cx));
    });
    // The rows are still there, but the lock on the other one has to go.
    let free = "set lock_timeout = '5s'; update t set name = 'free' where id = 2 returning name";
    assert_eq!(t.sql(free), [Some("free".into())]);
    t.save();
    assert!(t.problem().contains("is closed"), "{}", t.problem());
    assert!(t.act(|view, _, cx| view.has_changes(cx)));
}

#[gpui_kit::test]
fn a_script_that_changes_how_values_are_written_locks_its_rows(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_written", PEOPLE, cx) else {
        return;
    };
    t.query(ROWS);
    t.run("select * from grid_written.t; set datestyle = 'German'; select * from grid_written.t");
    let views = t.views();
    for view in &views {
        t.app.wait(|_, cx| view.read(cx).is_resolved());
    }
    let why = |t: &mut Tester, ix: usize| {
        t.app
            .update(|_, cx| views[ix].read(cx).why_fixed(cx).unwrap_or_default())
    };
    assert!(why(&mut t, 0).contains("writes values"));
    assert_eq!(why(&mut t, 1), "");

    // A changed result from before a run is safe from what that run does.
    t.view = views[1].clone();
    t.set(0, 1, "x");
    t.run("set datestyle = 'ISO'");
    t.save();
    assert!(t.problem().contains("settings"), "{}", t.problem());

    // If it can't be seen in the text, it is noticed afterwards.
    t.query(ROWS);
    t.run("select * from grid_written.t; do $$ begin set datestyle = 'German'; end $$");
    t.view = t.views().pop().unwrap();
    t.app.wait(|_, cx| t.view.read(cx).is_resolved());
    t.set(0, 1, "y");
    t.save();
    assert!(t.problem().contains("isn't known"), "{}", t.problem());
}

#[gpui_kit::test]
fn results_have_the_tools_of_the_grid(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_tools", PEOPLE, cx) else {
        return;
    };
    t.query(ROWS);
    t.run("select 1 as one; select id, name from grid_tools.t where id < 3 order by id");
    t.view = t.views().pop().unwrap();
    t.app.wait(|_, cx| t.view.read(cx).is_resolved());
    t.idle();
    t.act(|view, _, cx| view.change_grid(cx, |grid| grid.selection.select_all()));
    let copied = t.copy_as(CopyAs::Csv, true);
    assert_eq!(copied.trim_end(), "id,name\n1,Ada\n2,Bob");
    t.select(0, 1);
    t.act(|view, window, cx| view.toggle_panel(window, cx));
    t.act(|view, _, _| assert!(view.has_panel));
}

#[gpui_kit::test]
fn saving_to_production_is_asked_about_once(cx: &mut TestAppContext) {
    let Some(mut t) = table("grid_live", PEOPLE, cx) else {
        return;
    };
    let name = "select name from t where id = 1";
    t.go_live();
    t.set(0, 1, "x");
    // No means that nothing is sent, and nothing is lost.
    t.save_and_ask();
    t.app.press("escape");
    t.idle();
    assert_eq!(t.sent(), [""; 0]);
    assert!(t.status().contains("still here"), "{}", t.status());
    assert_eq!(t.cells()[0], "1|x|1815-12-10|t");
    assert!(t.act(|view, _, cx| view.has_changes(cx)));
    // Yes saves once, however often somebody asks for it.
    t.save_and_ask();
    t.act(|view, window, cx| view.save(window, cx));
    t.app.update(|window, cx| window.click("run-anyway", cx));
    t.idle();
    assert!(!t.is_asked());
    assert_eq!(t.problem(), "");
    assert_eq!(t.sent().len(), 2, "{:?}", t.sent());
    assert_eq!(t.sql(name), [Some("x".into())]);

    // Whoever has just read the SQL isn't shown it again.
    t.set(0, 1, "y");
    t.act(|view, window, cx| view.preview_changes(window, cx));
    t.app.wait(|window, cx| window.has_active_dialog(cx));
    t.app.update(|window, cx| window.click("ok", cx));
    t.idle();
    assert!(!t.is_asked());
    assert_eq!(t.sent().len(), 4, "{:?}", t.sent());
    assert_eq!(t.sql(name), [Some("y".into())]);
}

#[gpui_kit::test]
fn results_are_saved_to_production_after_a_question(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_live_query", MANY, cx) else {
        return;
    };
    t.go_live();
    t.query(ROWS);
    t.set(0, 1, "-1");
    t.save_and_ask();
    t.app.press("escape");
    t.idle();
    assert_eq!(t.sent(), [""; 0]);
    // The query still waits, as nothing needed its session.
    assert!(t.act(|view, _, cx| view.grid(cx).is_waiting_for_more()));
    t.save_and_ask();
    t.app.update(|window, cx| window.click("run-anyway", cx));
    t.idle();
    assert_eq!(t.problem(), "");
    assert_eq!(t.sql("select n from t where id = 1"), [Some("-1".into())]);
}

#[gpui_kit::test]
fn a_look_at_the_sql_does_not_replace_the_name(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_live_name", PEOPLE, cx) else {
        return;
    };
    t.go_live();
    let id = t.connection;
    let insert = t
        .app
        .update(|_, cx| guard::allows_seen(id, "insert into t values (1)", cx));
    assert!(!t.is_asked());
    drop(insert);
    let answer = t
        .app
        .update(|_, cx| guard::allows_seen(id, "delete from t", cx));
    assert!(t.is_asked());
    // A click alone isn't enough.
    t.app.press("enter");
    assert!(t.is_asked());
    t.app.input("Live");
    t.app.press("enter");
    assert!(!t.is_asked());
    drop(answer);
}

#[gpui_kit::test]
fn changed_rows_survive_a_reconnect(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_reconnect", MANY, cx) else {
        return;
    };
    // A result whose query still waits for somebody to scroll down.
    t.query(ROWS);
    let result = t.view.clone();
    t.set(0, 1, "-1");
    t.open_table("few");
    let rows = t.view.clone();
    t.set(1, 1, "-2");
    t.lose_connection();
    for (view, table, ix, id) in [(&rows, "few", 1, 2), (&result, "t", 0, 1)] {
        t.view = view.clone();
        assert!(t.act(|view, _, cx| view.has_changes(cx)));
        assert_eq!(t.cells()[ix], format!("{id}|-{id}"));
        // The tab gets its session back in the background.
        t.app.wait(|window, cx| {
            view.update(cx, |view, cx| {
                if view.has_changes(cx) && view.work.is_none() {
                    view.save(window, cx);
                }
                !view.has_changes(cx) && view.work.is_none()
            })
        });
        let saved = t.sql(&format!("select n from {table} where id = {id}"));
        assert_eq!(saved, [Some(format!("-{id}"))]);
    }
}

#[gpui_kit::test]
fn a_table_with_more_rows_can_be_read_again(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_more", MANY, cx) else {
        return;
    };
    t.open_table("t");
    t.app.pass(std::time::Duration::from_millis(100));
    assert!(t.act(|view, _, cx| view.has_more(cx)));
    // Nothing runs until somebody scrolls down, so there is nothing to stop.
    t.app.update(|window, _| {
        assert_eq!(window.find_all("table-stop").len(), 0);
        window.find("table-refresh");
    });
}
