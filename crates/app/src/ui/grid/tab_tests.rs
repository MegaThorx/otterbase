//! Changed rows in the results of query tabs, and what happens to them when
//! something else goes on in the tab, or when it closes.

use gpui_kit::{Entity, TestAppContext, component::WindowExt as _, test::TestWindowExt as _};
use otterbase_core::{ConnectionProfile, TransactionState, parse_url};

use super::{
    CopyAs, GridView,
    tests::{PEOPLE, Tester, start, table},
};
use crate::{features::query::QueryEditor, shell, state::State};

const ROWS: &str = "select * from $.t order by id";
/// More than fit into a page.
const MANY: &str = "create table t (id int primary key, n int);
    insert into t select n, n from generate_series(1, 25000) n";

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
    assert!(
        t.problem().contains("Run the query again"),
        "{}",
        t.problem()
    );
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
