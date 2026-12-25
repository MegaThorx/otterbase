//! The grid in the whole app, on a real server. Without OTTERBASE_TEST_URL
//! there is nothing to test.

use gpui_kit::{
    AppContext as _, ClipboardItem, Context, ElementId, Entity, Focusable as _, TestAppContext,
    Window, test::TestWindowExt as _,
};
use otterbase_core::{ConnectionProfile, QueryEvent, catalog::ObjectName, data::Filter, parse_url};
use otterbase_store::Store;
use uuid::Uuid;

use super::{CopyAs, GridView, edits::RowId};
use crate::{
    features::{
        query::{self, QueryEditor},
        table_data::{self, TableData},
    },
    shell,
    state::State,
    tests::TestApp,
};

pub(super) struct Tester {
    pub app: TestApp,
    pub connection: Uuid,
    schema: &'static str,
    server: Server,
    pub view: Entity<GridView>,
    /// Where the database is, if it is a file.
    pub folder: Option<tempfile::TempDir>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Server {
    Postgres,
    Mysql,
    Sqlite,
}

/// Creates a schema with this name, which no other test uses, runs `sql` in
/// it, and opens its table `t`.
pub(super) fn table(schema: &'static str, sql: &str, cx: &mut TestAppContext) -> Option<Tester> {
    let mut tester = start(schema, sql, cx)?;
    tester.open_table("t");
    Some(tester)
}

pub(super) fn start(schema: &'static str, sql: &str, cx: &mut TestAppContext) -> Option<Tester> {
    start_on("OTTERBASE_TEST_URL", schema, sql, cx)
}

/// On the server that this variable leads to.
pub(super) fn start_on(
    variable: &str,
    schema: &'static str,
    sql: &str,
    cx: &mut TestAppContext,
) -> Option<Tester> {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return None;
    };
    let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
    let server = match profile.params.driver == "mysql" {
        true => Server::Mysql,
        false => Server::Postgres,
    };
    Some(start_with(profile, server, schema, sql, cx))
}

/// In a new file of SQLite.
pub(super) fn start_in_file(sql: &str, cx: &mut TestAppContext) -> Tester {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("test.db");
    let made = otterbase_core::driver::by_id("sqlite").unwrap();
    let path = path.to_str().unwrap();
    made.create_file(path).unwrap();
    let params = otterbase_core::ConnectionParams {
        driver: "sqlite".into(),
        file: path.to_owned(),
        ..Default::default()
    };
    let profile = ConnectionProfile::new(params);
    let mut tester = start_with(profile, Server::Sqlite, "main", sql, cx);
    tester.folder = Some(folder);
    tester
}

fn start_with(
    profile: ConnectionProfile,
    server: Server,
    schema: &'static str,
    sql: &str,
    cx: &mut TestAppContext,
) -> Tester {
    let mut app = TestApp::start(Store::in_memory(), cx);
    let connection = profile.id;
    let view = app.update(|window, cx| {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            connections.save(profile, cx);
            drop(connections.open(connection, cx));
        });
        cx.new(|cx| GridView::new("", false, window, cx))
    });
    app.wait(|_, cx| {
        let connections = State::global(cx).connections.read(cx);
        connections.connection(connection).is_some()
    });
    let mut tester = Tester {
        app,
        connection,
        schema,
        server,
        view,
        folder: None,
    };
    tester.sql(&match server {
        Server::Sqlite => sql.to_owned(),
        Server::Mysql => format!(
            "drop database if exists {schema}; create database {schema}; use {schema}; {sql}"
        ),
        Server::Postgres => format!(
            "drop schema if exists \"{schema}\" cascade; create schema \"{schema}\"; \
             set search_path = \"{schema}\"; {sql}"
        ),
    });
    tester
}

impl Tester {
    /// Runs SQL as somebody else, and returns the first column.
    pub fn sql(&mut self, sql: &str) -> Vec<Option<String>> {
        let id = self.connection;
        let connection = self.app.update(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            connections.connection(id).cloned().unwrap()
        });
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        let schema = self.schema;
        let sql = match self.server {
            // It doesn't exist yet when it is about to be created.
            Server::Mysql if sql.contains("create database") => sql.to_owned(),
            Server::Sqlite => sql.to_owned(),
            Server::Mysql => format!("use {schema}; {sql}"),
            Server::Postgres => format!("set search_path = \"{schema}\", public; {sql}"),
        };
        let query = session.execute(&sql, usize::MAX);
        let events = query.events();
        let mut found = Vec::new();
        loop {
            match events.recv_blocking().unwrap() {
                QueryEvent::Rows(batch) => {
                    let rows = 0..batch.rows();
                    found.extend(rows.map(|row| batch.cell(row, 0).map(str::to_owned)));
                }
                QueryEvent::Failed(error) => panic!("{}", error.message),
                QueryEvent::Finished { .. } => return found,
                _ => {}
            }
        }
    }

    pub fn open_table(&mut self, name: &str) {
        let (id, name) = (self.connection, ObjectName::new(self.schema, name));
        self.app.update(|window, cx| {
            table_data::open(id, name, Filter::default(), window, cx);
        });
        self.follow_table();
    }

    /// Waits for the rows of the active tab.
    pub fn follow_table(&mut self) {
        self.app.wait(|_, cx| {
            shell::active::<TableData>(cx).is_some_and(|table| {
                let table = table.read(cx);
                let results = table.results.read(cx);
                !table.is_busy(cx) && results.grid.read(cx).source.is_some()
            })
        });
        self.view = self.app.update(|_, cx| {
            let table = shell::active::<TableData>(cx).unwrap();
            table.read(cx).results.read(cx).grid.clone()
        });
        self.idle();
    }

    pub fn query(&mut self, sql: &str) {
        let id = self.connection;
        let sql = sql.replace("$", self.schema);
        let editor = self.app.update(|window, cx| {
            let editor = query::open(&sql, Some(id), window, cx);
            editor.update(cx, QueryEditor::run);
            editor
        });
        self.app.wait(|_, cx| {
            let results = editor.read(cx).results.read(cx);
            let grid = results.grid.read(cx);
            !editor.read(cx).is_busy(cx) && (grid.source.is_some() || grid.fixed.is_some())
        });
        self.view = self
            .app
            .update(|_, cx| editor.read(cx).results.read(cx).grid.clone());
        self.idle();
    }

    pub fn editor(&mut self) -> Entity<QueryEditor> {
        let editor = self.app.update(|_, cx| shell::active::<QueryEditor>(cx));
        editor.expect("a query tab")
    }

    pub fn titles(&mut self) -> Vec<String> {
        let editor = self.editor();
        self.app
            .update(|_, cx| editor.read(cx).outcome.read(cx).titles())
    }

    /// Waits until nothing is being saved, loaded, or sorted.
    pub fn idle(&mut self) {
        let view = self.view.clone();
        self.app.wait(|_, cx| view.read(cx).work.is_none());
        self.app.update(|_, _| {});
        self.app.update(|_, _| {});
    }

    pub fn act<T>(
        &mut self,
        act: impl FnOnce(&mut GridView, &mut Window, &mut Context<GridView>) -> T,
    ) -> T {
        let view = self.view.clone();
        self.app
            .update(|window, cx| view.update(cx, |view, cx| act(view, window, cx)))
    }

    pub fn click(&mut self, row: usize, column: usize) {
        self.app
            .update(|window, cx| window.click(cell(row, column), cx));
    }

    pub fn select(&mut self, row: usize, column: usize) {
        self.act(|view, _, cx| view.select_cell(row, column, cx));
    }

    /// The cells on the screen, `∅` for NULL and `…` for a default.
    pub fn cells(&mut self) -> Vec<String> {
        self.act(|view, _, cx| {
            let model = view.model(cx);
            let rows = (0..model.rows()).map(|row| {
                let id = model.row_id(row).unwrap();
                let cells = model
                    .shown
                    .iter()
                    .map(|shown| match model.cell(id, shown.column) {
                        super::model::Cell::Text(text) => text.to_owned(),
                        super::model::Cell::Null => "∅".into(),
                        super::model::Cell::Default => "…".into(),
                    });
                cells.collect::<Vec<_>>().join("|")
            });
            rows.collect()
        })
    }

    pub fn status(&mut self) -> String {
        self.act(|view, _, _| view.status.to_string())
    }

    pub fn problem(&mut self) -> String {
        self.act(|view, _, _| view.problem.clone().unwrap_or_default().to_string())
    }

    pub fn save(&mut self) {
        self.act(|view, window, cx| view.save(window, cx));
        self.idle();
    }

    pub fn set(&mut self, row: usize, column: usize, text: &str) {
        self.act(|view, _, cx| {
            let id = view.model(cx).row_id(row).unwrap();
            let value = super::editing::entered(view.model(cx).category(column), text.into());
            view.set_values(vec![(id, column, value)], cx);
        });
    }

    pub fn clipboard(&mut self) -> String {
        for _ in 0..200 {
            self.app.update(|_, _| {});
            let text = self
                .app
                .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
            if let Some(text) = text {
                return text;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("nothing was copied");
    }

    pub fn copy_as(&mut self, how: CopyAs, names: bool) -> String {
        self.app
            .update(|_, cx| cx.write_to_clipboard(ClipboardItem { entries: vec![] }));
        self.act(|view, window, cx| view.copy_as(how, names, window, cx));
        self.clipboard()
    }

    pub fn paste(&mut self, text: &str) {
        let item = ClipboardItem::new_string(text.to_owned());
        self.app.update(|_, cx| cx.write_to_clipboard(item));
        self.act(|view, window, cx| view.paste(false, window, cx));
        // It is read on another thread.
        std::thread::sleep(std::time::Duration::from_millis(30));
        self.idle();
    }
}

/// How the toolkit names a cell. The first column holds the row numbers.
fn cell(row: usize, column: usize) -> ElementId {
    ElementId::from(("table-cell", ((row as u64) << 32) | (column as u64 + 1)))
}

pub(super) const PEOPLE: &str = "create table t (id int primary key, name text, born date, ok boolean);
    insert into t values (1, 'Ada', '1815-12-10', true), (2, 'Bob', null, false), (3, null, null, null);";

#[gpui_kit::test]
fn mouse_and_keys_select_and_edit(cx: &mut TestAppContext) {
    let Some(mut t) = table("grid_keys", PEOPLE, cx) else {
        return;
    };
    assert_eq!(t.cells(), ["1|Ada|1815-12-10|t", "2|Bob|∅|f", "3|∅|∅|∅"]);
    t.click(0, 1);
    let head = |t: &mut Tester| t.act(|view, _, cx| view.grid(cx).selection.head());
    assert_eq!(head(&mut t), Some((0, 1)));
    t.app.press("down");
    assert_eq!(head(&mut t), Some((1, 1)));
    t.app.press("shift-right");
    assert_eq!(t.copy_as(CopyAs::Tsv, false), "Bob\t");
    t.app.press("up");

    // Typing replaces, Enter accepts and goes down.
    t.app.update(|window, cx| window.input("E", cx));
    assert!(t.act(|view, _, cx| view.is_editing(cx)));
    t.app.input("ve");
    t.app.press("enter");
    assert!(!t.act(|view, _, cx| view.is_editing(cx)));
    assert_eq!(t.cells()[0], "1|Ada|Eve|t");
}

#[gpui_kit::test]
fn changes_are_marked_undone_and_saved(cx: &mut TestAppContext) {
    let sql = "create table t (id int generated always as identity primary key, name text not null,
        size numeric(6,2) default 1.5, twice numeric generated always as (size * 2) stored);
        insert into t (name) values ('a'), ('b'), ('c')";
    let Some(mut t) = table("grid_changes", sql, cx) else {
        return;
    };
    assert_eq!(
        t.cells(),
        ["1|a|1.50|3.00", "2|b|1.50|3.00", "3|c|1.50|3.00"]
    );
    t.set(0, 1, "x");
    t.set(0, 2, "7");
    // The value there was is no change.
    t.set(1, 1, "b");
    t.select(2, 1);
    t.act(|view, _, cx| view.delete_rows(cx));
    let count = |t: &mut Tester| t.act(|view, _, cx| view.model(cx).edits.count());
    assert_eq!(count(&mut t), 2);
    let focused = t.act(|view, window, cx| view.focus_handle(cx).is_focused(window));
    assert!(focused);
    assert!(t.app.update(|_, cx| super::current(cx)).is_some());
    t.app.press("ctrl-z");
    assert_eq!(count(&mut t), 1);
    t.app.press("ctrl-shift-z");
    assert_eq!(count(&mut t), 2);

    // Locked columns say why.
    t.set(0, 0, "9");
    assert!(t.status().contains("numbers this column"), "{}", t.status());
    t.set(0, 3, "9");
    assert!(t.status().contains("computes"), "{}", t.status());
    // It is about that cell alone.
    t.select(1, 1);
    assert!(t.status().contains("3 rows"), "{}", t.status());

    t.app.press("alt-insert");
    assert_eq!(t.cells()[0], "…|…|…|…");
    t.app.input("new");
    t.app.press("enter");
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.cells(),
        ["4|new|1.50|3.00", "1|x|7.00|14.00", "2|b|1.50|3.00"]
    );
    assert_eq!(t.status(), "Saved 3 rows.");
    let rows = t.sql("select t::text from t order by id");
    let rows: Vec<_> = rows.into_iter().flatten().collect();
    assert_eq!(
        rows,
        ["(1,x,7.00,14.00)", "(2,b,1.50,3.00)", "(4,new,1.50,3.00)"]
    );

    // A failure saves nothing and shows where it was.
    t.set(1, 1, "y");
    t.set(2, 2, "123456");
    t.save();
    assert!(
        t.problem().contains("numeric field overflow"),
        "{}",
        t.problem()
    );
    let failed = t.act(|view, _, cx| view.grid(cx).failed.iter().copied().collect::<Vec<_>>());
    assert_eq!(failed, [RowId::Read(1)]);
    assert_eq!(t.sql("select name from t where id = 1"), [Some("x".into())]);
    t.act(|view, _, cx| view.discard(cx));
    assert_eq!(t.cells()[1], "1|x|7.00|14.00");
    assert_eq!(t.problem(), "");

    // Duplicates leave the number to the server.
    t.select(1, 1);
    t.act(GridView::duplicate_rows);
    t.idle();
    assert_eq!(t.cells()[0], "…|x|7.00|…");
    t.save();
    assert_eq!(t.cells()[0], "5|x|7.00|14.00");
}

#[gpui_kit::test]
fn conflicts_are_shown_and_resolved(cx: &mut TestAppContext) {
    let sql = "create table t (a int, b text, c text, d text, primary key (a, b));
        insert into t values (1, 'x', 'c1', 'd1'), (2, 'y', 'c2', 'd2'), (3, 'z', 'c3', 'd3')";
    let Some(mut t) = table("grid_conflicts", sql, cx) else {
        return;
    };
    // Others may change other columns.
    t.sql("update t set d = 'theirs' where a = 1");
    t.set(0, 2, "mine");
    t.save();
    assert_eq!(t.cells()[0], "1|x|mine|theirs");

    t.set(0, 2, "again");
    t.set(1, 2, "mine");
    t.set(2, 2, "gone");
    t.sql("update t set c = 'theirs' where a = 2; delete from t where a = 3");
    t.save();
    assert_eq!(t.act(|view, _, _| view.conflicts.len()), 2);
    assert_eq!(t.sql("select c from t where a = 1"), [Some("mine".into())]);
    t.act(|view, window, cx| view.show_conflicts(window, cx));
    t.app.update(|window, cx| {
        window.click("keep-mine", cx);
    });
    assert_eq!(t.cells(), ["1|x|again|theirs", "2|y|mine|d2"]);
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select c from t order by a"),
        [Some("again".into()), Some("mine".into())]
    );

    t.set(1, 2, "more");
    t.sql("update t set c = 'theirs' where a = 2");
    t.save();
    t.act(|view, _, cx| view.resolve(false, cx));
    assert_eq!(t.cells()[1], "2|y|theirs|d2");
    assert!(!t.act(|view, _, cx| view.has_changes(cx)));
}

#[gpui_kit::test]
fn blocks_are_pasted(cx: &mut TestAppContext) {
    let sql = "create table t (id int primary key, a text, n int, ok boolean);
        insert into t select i, 'a' || i, i, true from generate_series(1, 3) i";
    let Some(mut t) = table("grid_paste", sql, cx) else {
        return;
    };
    t.select(1, 1);
    t.paste("one\t\"tab\there\"\n\"two \"\"lines\"\"\nhere\"\t\nthree\t7\r\n");
    assert_eq!(
        t.cells(),
        [
            "…|three|7|…",
            "1|a1|1|t",
            "2|one|tab\there|t",
            "3|two \"lines\"\nhere|∅|t"
        ]
    );
    assert_eq!(t.status(), "1 row was added at the top. Not saved yet.");

    // One value fills everything that is selected.
    t.act(|view, _, cx| view.discard(cx));
    t.select(0, 1);
    for keys in ["shift-down", "shift-down"] {
        t.app.press(keys);
    }
    t.paste("same");
    assert_eq!(t.cells(), ["1|same|1|t", "2|same|2|t", "3|same|3|t"]);
    t.app.press("ctrl-alt-n");
    assert_eq!(t.cells(), ["1|∅|1|t", "2|∅|2|t", "3|∅|3|t"]);

    // Between grids NULL and empty text stay apart.
    t.set(0, 1, "");
    t.act(|view, window, cx| view.copy(window, cx));
    t.clipboard();
    t.select(0, 1);
    t.act(|view, window, cx| view.paste(false, window, cx));
}

#[gpui_kit::test]
fn results_of_queries_can_be_changed(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_query", PEOPLE, cx) else {
        return;
    };
    t.query("select upper(name) as loud, name, id from $.t order by id");
    assert_eq!(t.cells(), ["ADA|Ada|1", "BOB|Bob|2", "∅|∅|3"]);
    t.set(0, 0, "x");
    assert_eq!(t.status(), "This column was computed by the query.");
    t.set(0, 1, "Ida");
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(t.cells()[0], "ADA|Ida|1");
    assert_eq!(
        t.sql("select name from t where id = 1"),
        [Some("Ida".into())]
    );

    // Running again never drops changes.
    t.set(0, 1, "lost?");
    let editor = t.editor();
    t.app
        .update(|_, cx| editor.update(cx, |editor, cx| editor.run_sql("select 1".into(), cx)));
    t.app.wait(|_, cx| !editor.read(cx).is_running(cx));
    assert_eq!(t.titles(), ["t", "select 1"]);
    assert_eq!(t.cells()[0], "ADA|lost?|1");
    // Once they are saved, the next run may take the place of the rows.
    t.save();
    assert_eq!(t.cells()[0], "ADA|lost?|1");
    t.app
        .update(|_, cx| editor.update(cx, |editor, cx| editor.run_sql("select 2".into(), cx)));
    t.app.wait(|_, cx| !editor.read(cx).is_running(cx));
    assert_eq!(t.titles(), ["select 2"]);

    let why = |t: &mut Tester| t.act(|view, _, cx| view.why_fixed(cx).unwrap_or_default());
    t.query("select name from $.t");
    assert!(why(&mut t).contains("key"), "{}", why(&mut t));
    t.query("select 1 as one");
    assert!(why(&mut t).contains("no table"), "{}", why(&mut t));
    t.query("select a.id, a.name from $.t a, $.t b");
    assert!(why(&mut t).contains("more than once"), "{}", why(&mut t));
}

#[gpui_kit::test]
fn loaded_rows_are_filtered_and_sorted(cx: &mut TestAppContext) {
    let Some(mut t) = start("grid_memory", PEOPLE, cx) else {
        return;
    };
    t.query("select n, n % 3 as rest from generate_series(1, 12) n");
    t.act(|view, window, cx| view.sort_by(1, Some(true), false, window, cx));
    t.act(|view, window, cx| view.sort_by(0, Some(true), true, window, cx));
    t.idle();
    t.app.wait({
        let view = t.view.clone();
        move |_, cx| view.read(cx).model(cx).row_id(0) == Some(RowId::Read(10))
    });
    assert_eq!(t.cells()[..5], ["11|2", "8|2", "5|2", "2|2", "10|1"]);
    t.select(0, 1);
    t.act(|view, window, cx| {
        view.filter_by_value(otterbase_core::data::Operator::Is, window, cx);
    });
    t.app.wait({
        let view = t.view.clone();
        move |_, cx| view.read(cx).model(cx).rows() == 4
    });
    assert_eq!(t.cells(), ["11|2", "8|2", "5|2", "2|2"]);
    let text = t.act(|view, _, cx| view.arranged_text(cx).unwrap());
    assert_eq!(text, "4 of 12 rows");

    // Groups count what is on the screen.
    t.act(|view, window, cx| view.group_by(Some(1), window, cx));
    let groups = t.act(|view, _, _| view.groups.clone().unwrap());
    let grid = t.app.update(|_, cx| groups.read(cx).grid());
    t.app.wait({
        let grid = grid.clone();
        move |_, cx| grid.read(cx).model(cx).rows() == 1
    });
    let parent = std::mem::replace(&mut t.view, grid);
    assert_eq!(t.cells(), ["2|4"]);
    t.view = parent;
}

#[gpui_kit::test]
fn the_server_filters_sorts_and_groups(cx: &mut TestAppContext) {
    let sql = "create table t (id int primary key, \"Odd name\" text, n numeric);
        insert into t select i, 'v' || i % 4, i * 1.1 from generate_series(1, 100) i";
    let Some(mut t) = table("grid_server", sql, cx) else {
        return;
    };
    t.act(|view, window, cx| view.sort_by(0, Some(true), false, window, cx));
    t.follow_table();
    assert_eq!(t.cells()[0], "100|v0|110.0");
    t.select(1, 1);
    t.app.press("ctrl-shift-f");
    t.follow_table();
    assert_eq!(t.cells()[..2], ["99|v3|108.9", "95|v3|104.5"]);
    assert_eq!(t.cells().len(), 25);
    let filter = t.act(|view, _, _| {
        let mut filter = view.filter.clone();
        filter.sql = "id < 10".into();
        filter
    });
    t.act(|view, window, cx| view.apply_filter(filter, window, cx).unwrap());
    t.follow_table();
    assert_eq!(t.cells(), ["7|v3|7.7", "3|v3|3.3"]);

    // Counting covers the same rows.
    let count = |t: &mut Tester| {
        let table = t
            .app
            .update(|_, cx| shell::active::<TableData>(cx).unwrap());
        t.app
            .update(|_, cx| table.update(cx, |table, cx| table.count(cx)));
        let counted = table.clone();
        t.app.wait(move |_, cx| {
            counted
                .read(cx)
                .count_text(cx)
                .is_some_and(|text| !text.starts_with("Counting"))
        });
        t.app.update(|_, cx| table.read(cx).count_text(cx).unwrap())
    };
    assert_eq!(count(&mut t), "2 rows meet the filter");
    // The line about the rows says so already.
    assert!(t.status().starts_with("2 rows in"), "{}", t.status());
    let note = t.app.update(|_, cx| {
        let table = shell::active::<TableData>(cx).unwrap();
        table.read(cx).count_note(cx)
    });
    assert_eq!(note, None);

    // Changes are only dropped if the user says so.
    t.set(0, 1, "mine");
    t.act(|view, window, cx| view.clear_sort(window, cx));
    assert_eq!(t.cells()[0], "7|mine|7.7");
    t.app.press("escape");
    assert!(t.act(|view, _, cx| view.has_changes(cx)));
    t.act(|view, _, cx| view.discard(cx));

    // A mistake in the condition is shown in place of the rows.
    let broken = Filter {
        sql: "nothing = 1".into(),
        ..Filter::default()
    };
    t.act(|view, window, cx| view.apply_filter(broken, window, cx).unwrap());
    t.app.wait({
        let view = t.view.clone();
        move |_, cx| view.read(cx).is_failure
    });
    assert!(t.status().contains("nothing"), "{}", t.status());
    assert_eq!(t.cells().len(), 0);
    t.act(|view, window, cx| view.apply_filter(Filter::default(), window, cx).unwrap());
    t.follow_table();
    assert_eq!(t.cells().len(), 100);
    assert_eq!(count(&mut t), "100 rows");

    t.act(|view, window, cx| view.group_by(Some(1), window, cx));
    let groups = t.act(|view, _, _| view.groups.clone().unwrap());
    let grid = t.app.update(|_, cx| groups.read(cx).grid());
    t.app.wait({
        let grid = grid.clone();
        move |_, cx| grid.read(cx).model(cx).rows() == 4
    });
    t.view = grid;
    t.select(2, 0);
    let value = t.cells()[2].clone();
    assert!(value.ends_with("|25"), "{value}");
    t.act(|view, _, cx| view.drill_down(cx));
    t.follow_table();
    assert_eq!(t.cells().len(), 25);
}

#[gpui_kit::test]
fn foreign_keys_lead_there_and_back(cx: &mut TestAppContext) {
    let sql = "create table \"Parent\" (a int, b text, note text, primary key (a, b));
        create table t (id int primary key, pa int, pb text, foreign key (pa, pb) references \"Parent\");
        insert into \"Parent\" values (1, 'x', 'p1'), (1, 'y', 'p2');
        insert into t values (10, 1, 'y'), (11, 1, 'x'), (12, 1, 'y'), (13, null, 'y')";
    let Some(mut t) = table("grid_keys_away", sql, cx) else {
        return;
    };
    t.select(0, 2);
    t.app.press("f4");
    t.follow_table();
    assert_eq!(t.cells(), ["1|y|p2"]);
    let name = |t: &mut Tester| {
        t.app.update(|_, cx| {
            let table = shell::active::<TableData>(cx).unwrap();
            table.read(cx).table().name.clone()
        })
    };
    assert_eq!(name(&mut t), "Parent");

    // Nothing here is a foreign key, but one other table refers to the row.
    t.select(0, 0);
    t.app.press("f4");
    t.follow_table();
    assert_eq!(t.cells(), ["10|1|y", "12|1|y"]);
    t.app.press("alt-left");
    t.follow_table();
    assert_eq!(name(&mut t), "Parent");
    t.app.press("alt-left");
    t.follow_table();
    assert_eq!(t.cells().len(), 4);
    t.select(3, 1);
    t.app.press("f4");
    assert!(t.status().contains("refers to nothing"));
    t.app.press("alt-right");
    t.follow_table();
    assert_eq!(t.cells(), ["1|y|p2"]);

    // From a query it opens a tab.
    t.query("select id, pa, pb from $.t where id = 11");
    t.select(0, 1);
    t.act(|view, _, cx| view.follow_reference(cx));
    t.follow_table();
    assert_eq!(t.cells(), ["1|x|p1"]);
}

#[gpui_kit::test]
fn rows_without_a_key_are_told_apart(cx: &mut TestAppContext) {
    let sql = "create table t (a int, b text);
        insert into t values (1, 'same'), (1, 'same'), (2, repeat('long ', 5000))";
    let Some(mut t) = table("grid_no_key", sql, cx) else {
        return;
    };
    t.set(1, 1, "other");
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select b from t where a = 1 order by b"),
        [Some("other".into()), Some("same".into())]
    );
    // The address is another one now, and is known.
    t.set(1, 1, "third");
    // Only the start of this value was read, but all of it is compared.
    t.set(2, 0, "3");
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select a || ' ' || length(b) from t order by a, b"),
        [
            Some("1 4".into()),
            Some("1 5".into()),
            Some("3 25000".into())
        ]
    );
    t.sql("update t set b = 'theirs' where b = 'same'");
    t.set(0, 0, "9");
    t.save();
    assert_eq!(t.act(|view, _, _| view.conflicts.len()), 1);
}

#[gpui_kit::test]
fn the_panel_shows_and_changes_values(cx: &mut TestAppContext) {
    let sql = "create table t (id int primary key, doc jsonb, tags text[], data bytea, big text);
        insert into t values (1, '{\"a\": 1.10, \"b\": [1, 2]}', '{x,NULL,\"a b\"}', '\\x89504e47', repeat('0123456789', 2000)),
            (2, null, null, null, 'short')";
    let Some(mut t) = table("grid_panel", sql, cx) else {
        return;
    };
    t.select(0, 1);
    t.app.press("f3");
    let panel = t.act(|view, _, _| view.panel.clone());
    let text = |t: &mut Tester| {
        let panel = panel.clone();
        t.app.update(|_, cx| panel.read(cx).text(cx))
    };
    assert_eq!(
        text(&mut t),
        "{\n  \"a\": 1.10,\n  \"b\": [\n    1,\n    2\n  ]\n}"
    );
    let write = |t: &mut Tester, text: &'static str| {
        let panel = panel.clone();
        t.app.update(|window, cx| {
            let editor = panel.read(cx).editor();
            editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
        });
    };
    // Mistakes are kept from the server.
    write(&mut t, "{\"a\": }");
    t.act(|view, window, cx| view.settle(window, cx, |_, _, _| panic!("this is no JSON")));
    assert!(t.app.update(|_, cx| panel.read(cx).has_problem()));
    write(&mut t, "{\"a\": 2.50}");
    t.app.press("ctrl-s");
    t.idle();
    assert_eq!(t.problem(), "");
    assert_eq!(t.cells()[0].split('|').nth(1), Some("{\"a\": 2.50}"));

    // What was typed belongs to the cell it was typed for.
    t.select(1, 4);
    assert_eq!(text(&mut t), "short");
    write(&mut t, "two\nlines");
    t.select(0, 0);
    assert_eq!(t.cells()[1], "2|∅|∅|∅|two\nlines");

    // Long values come in full when they are needed.
    let length = |t: &mut Tester| t.cells()[0].rsplit('|').next().unwrap().len();
    assert!(length(&mut t) < 20_000);
    t.act(|view, window, cx| {
        view.with_whole_values(vec![(RowId::Read(0), 4)], window, cx, |_, _, _| {});
    });
    t.idle();
    assert_eq!(length(&mut t), 20_000);

    // Long JSON is read on another thread.
    t.save();
    t.sql("update t set doc = (select jsonb_agg(g) from generate_series(1, 10000) g) where id = 1");
    t.act(|view, window, cx| view.sort_by(0, Some(false), false, window, cx));
    t.follow_table();
    t.select(0, 1);
    t.act(|view, window, cx| {
        view.with_whole_values(vec![(RowId::Read(0), 1)], window, cx, |_, _, _| {});
    });
    t.idle();
    t.app.wait({
        let panel = panel.clone();
        move |_, cx| panel.read(cx).text(cx).ends_with("  10000\n]")
    });

    // Without the panel, the keys belong to the rows again.
    t.app.update(|window, cx| {
        let editor = panel.read(cx).editor();
        editor.update(cx, |editor, cx| {
            editor.set_value("[]", window, cx);
            editor.focus(window, cx);
        });
    });
    t.app.press("f3");
    assert!(t.act(|view, _, cx| view.has_changes(cx)));
    t.app.press("ctrl-z");
    assert!(!t.act(|view, _, cx| view.has_changes(cx)));
    t.select(1, 1);
    t.app.input("nothing = 1");
    t.app.press("enter");
    assert!(!t.act(|view, _, cx| view.has_changes(cx)));
    t.app.press("escape");
    t.app.press("f3");

    // The form changes the same cells.
    t.select(1, 0);
    t.app.update(|window, cx| {
        panel.update(cx, |panel, cx| panel.show_row(window, cx));
        let field = panel.read(cx).field(1);
        field.update(cx, |field, cx| field.set_value("[1]", window, cx));
    });
    t.app.press("ctrl-s");
    t.idle();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select doc || jsonb_build_array(big) from t where id = 2"),
        [Some("[1, \"two\\nlines\"]".into())]
    );
}

#[gpui_kit::test]
fn arrays_are_changed_item_by_item(cx: &mut TestAppContext) {
    let sql = "create table t (id int primary key, tags text[]);
        insert into t values (1, '{x,\"a, b\",\"\"}')";
    let Some(mut t) = table("grid_items", sql, cx) else {
        return;
    };
    t.select(0, 1);
    t.app.press("f3");
    let panel = t.act(|view, _, _| view.panel.clone());
    let click = |t: &mut Tester, name: &'static str, ix: usize| {
        t.app
            .update(|window, cx| window.click(ElementId::from((name, ix)), cx));
    };
    click(&mut t, "item-null", 0);
    click(&mut t, "item-down", 0);
    t.app
        .update(|window, cx| window.click(ElementId::from("item-add"), cx));
    t.app.update(|window, cx| {
        let item = panel.read(cx).item(3);
        item.update(cx, |item, cx| item.set_value("say \"hi\"", window, cx));
    });
    t.app.press("ctrl-s");
    t.idle();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select array_to_json(tags) from t"),
        [Some(r#"["a, b",null,"","say \"hi\""]"#.into())]
    );
}

#[gpui_kit::test]
fn pictures_load_by_themselves(cx: &mut TestAppContext) {
    // Only how it starts matters here.
    let sql = "create table t (id int primary key, data bytea);
        insert into t values
            (1, '\\x89504e470d0a1a0a' || decode(repeat('00', 100000), 'hex')),
            (2, decode(repeat('01', 100000), 'hex')),
            (3, '\\x89504e470d0a1a0a' || decode(repeat('00', 6000000), 'hex'))";
    let Some(mut t) = table("grid_pictures", sql, cx) else {
        return;
    };
    let is_cut = |t: &mut Tester, row: u32| {
        t.act(move |view, _, cx| view.model(cx).is_cut(RowId::Read(row), 1))
    };
    t.app.press("f3");
    t.select(0, 1);
    assert!(is_cut(&mut t, 0));
    let view = t.act(|_, _, cx| cx.entity());
    t.app
        .wait(move |_, cx| !view.read(cx).model(cx).is_cut(RowId::Read(0), 1));
    // Not what is no picture, or too large.
    for row in [1, 2] {
        t.select(row as usize, 1);
        t.app.pass(std::time::Duration::from_secs(1));
        std::thread::sleep(std::time::Duration::from_millis(300));
        t.app.pass(std::time::Duration::from_secs(1));
        assert!(is_cut(&mut t, row));
    }
}

#[gpui_kit::test]
fn what_cannot_be_changed_is_explained(cx: &mut TestAppContext) {
    let sql = "create table t (id int primary key, n int check (n > 0), twice int generated always as (n * 2) stored);
        insert into t values (1, 1), (2, 2);
        create view v as select * from t";
    let Some(mut t) = table("grid_refused", sql, cx) else {
        return;
    };
    // The server's answer is shown, and the changes stay.
    t.set(0, 1, "5");
    t.set(1, 1, "-1");
    t.save();
    assert!(t.problem().contains("t_n_check"), "{}", t.problem());
    assert_eq!(t.cells(), ["1|5|2", "2|-1|4"]);
    assert_eq!(
        t.sql("select n from t order by id"),
        [Some("1".into()), Some("2".into())]
    );
    t.act(|view, _, cx| view.discard(cx));
    t.set(0, 2, "7");
    assert!(t.status().contains("computes"), "{}", t.status());
    assert_eq!(t.cells(), ["1|1|2", "2|2|4"]);

    let why = |t: &mut Tester| {
        t.act(|view, _, cx| view.why_fixed(cx))
            .unwrap_or_default()
            .to_string()
    };
    t.open_table("v");
    assert!(why(&mut t).contains("is a view"), "{}", why(&mut t));
    t.query("select n from $.t");
    assert!(why(&mut t).contains("key of t: id"), "{}", why(&mut t));
    t.query("select 1 as one");
    assert!(why(&mut t).contains("no table"), "{}", why(&mut t));
    t.query("select a.id, b.id as other from $.t a, $.t b");
    assert!(!why(&mut t).is_empty());
}

#[gpui_kit::test]
fn cells_are_copied_in_many_formats(cx: &mut TestAppContext) {
    let sql = "create table t (id int primary key, name text, n numeric, d numeric generated always as (n * 2) stored);
        insert into t values (1, 'O''Hara', 1.50), (2, null, 2)";
    let Some(mut t) = table("grid_copy", sql, cx) else {
        return;
    };
    t.act(|view, _, cx| view.change_grid(cx, |grid| grid.selection.select_all()));
    assert_eq!(
        t.copy_as(CopyAs::Csv, true),
        "id,name,n,d\n1,O'Hara,1.50,3.00\n2,,2,4"
    );
    assert_eq!(
        t.copy_as(CopyAs::Insert, true),
        "insert into \"grid_copy\".\"t\" (\"id\", \"name\", \"n\") values\n  (1, 'O''Hara', 1.50),\n  (2, null, 2);"
    );
    let json = t.copy_as(CopyAs::Json, true);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json[0]["name"], "O'Hara");
    let markdown = t.copy_as(CopyAs::Markdown, true);
    assert!(markdown.starts_with("| id | name"), "{markdown}");
    // The key comes along even if it isn't selected.
    t.select(0, 1);
    assert_eq!(
        t.copy_as(CopyAs::Update, true),
        "update \"grid_copy\".\"t\" set \"name\" = 'O''Hara' where \"id\" = 1;"
    );
    t.app.press("shift-down");
    assert_eq!(t.copy_as(CopyAs::InList, true), "('O''Hara')");
}

#[gpui_kit::test]
fn columns_are_arranged_and_come_back(cx: &mut TestAppContext) {
    let Some(mut t) = table("grid_columns", PEOPLE, cx) else {
        return;
    };
    t.act(|view, _, cx| {
        view.hide_column(1, cx);
        view.toggle_frozen(3, cx);
    });
    assert_eq!(t.cells()[0], "t|1|1815-12-10");
    t.app.press("f5");
    t.follow_table();
    assert_eq!(t.cells()[0], "t|1|1815-12-10");
    let saved = t.app.update(|_, cx| {
        use crate::registry::Document as _;
        shell::active::<TableData>(cx).unwrap().read(cx).save(cx)
    });
    t.app.update(|window, cx| {
        let table = shell::open::<TableData>(saved, window, cx);
        table.update(cx, |table, cx| table.load(true, cx));
    });
    t.follow_table();
    assert_eq!(t.cells()[0], "t|1|1815-12-10");
    t.act(|view, _, cx| view.show_all_columns(cx));
    assert_eq!(t.cells()[0].matches('|').count(), 3);
}

#[gpui_kit::test]
fn a_tab_with_changes_asks_before_it_closes(cx: &mut TestAppContext) {
    let Some(mut t) = table("grid_close", PEOPLE, cx) else {
        return;
    };
    let is_open = |t: &mut Tester| {
        t.app
            .update(|_, cx| shell::active::<TableData>(cx).is_some())
    };
    t.set(0, 1, "x");
    t.app.press("ctrl-w");
    assert!(is_open(&mut t));
    t.app.press("escape");
    assert!(is_open(&mut t));
    assert!(t.act(|view, _, cx| view.has_changes(cx)));
    t.app.press("ctrl-w");
    t.app.update(|window, cx| window.click("ok", cx));
    t.app.update(|_, _| {});
    assert!(!is_open(&mut t));
}

#[gpui_kit::test]
fn selected_cells_are_summed_exactly(cx: &mut TestAppContext) {
    let sql = "create table t (id int primary key, n numeric);
        insert into t values (1, 0.1), (2, 0.2), (3, 0.30), (4, null), (5, 0.1)";
    let Some(mut t) = table("grid_totals", sql, cx) else {
        return;
    };
    t.click(0, 1);
    t.app
        .update(|window, cx| window.drag_to(cell(0, 1), cell(4, 1), cx));
    let view = t.view.clone();
    t.app.wait(move |_, cx| view.read(cx).totals.is_some());
    let text = t.act(|view, _, _| view.totals.as_ref().unwrap().text());
    assert_eq!(
        text,
        "Sum 0.70 · Average 0.175 · Min 0.1 · Max 0.30 · Cells 5 · Distinct 3 · NULL 1 · Rows 5"
    );
}

/// They lead from row to row as real ones do, as soon as they are added.
fn virtual_keys_lead_there_and_back(variable: &str, cx: &mut TestAppContext) {
    let sql = "create table t (id int primary key, owner int);
        create table people (id int primary key, name varchar(20));
        insert into people values (1, 'Ann'), (2, 'Bob'); insert into t values (10, 2), (11, 2);";
    let schema: &'static str = format!("grid_virtual_keys_{}", std::process::id()).leak();
    let Some(mut t) = start_on(variable, schema, sql, cx) else {
        return;
    };
    t.open_table("t");
    t.select(0, 1);
    t.app.press("f4");
    assert!(t.status().contains("refers to nothing"));
    let of = |name: &str| ObjectName::new(schema, name);
    let key = otterbase_core::catalog::VirtualKey {
        table: of("t"),
        columns: vec!["owner".into()],
        references: of("people"),
        referenced_columns: vec!["id".into()],
    };
    let id = t.connection;
    t.app
        .update(|_, cx| crate::features::virtual_keys::add(id, vec![key], cx));
    t.app.press("f4");
    t.follow_table();
    assert_eq!(t.cells(), ["2|Bob"]);
    t.select(0, 0);
    t.app.press("f4");
    t.follow_table();
    assert_eq!(t.cells(), ["10|2", "11|2"]);
    let cascade = if t.server == Server::Mysql {
        ""
    } else {
        " cascade"
    };
    t.sql(&format!("drop schema {schema}{cascade}"));
}

#[gpui_kit::test]
fn virtual_keys_on_postgres(cx: &mut TestAppContext) {
    virtual_keys_lead_there_and_back("OTTERBASE_TEST_URL", cx);
}

#[gpui_kit::test]
fn virtual_keys_on_mysql(cx: &mut TestAppContext) {
    virtual_keys_lead_there_and_back("OTTERBASE_TEST_MYSQL_URL", cx);
}

#[gpui_kit::test]
fn virtual_keys_on_mariadb(cx: &mut TestAppContext) {
    virtual_keys_lead_there_and_back("OTTERBASE_TEST_MARIADB_URL", cx);
}
