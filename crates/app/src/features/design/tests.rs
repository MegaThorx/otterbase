//! Against the server in OTTERBASE_TEST_URL. Each test has a schema of its own.

use std::{
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread::Thread,
    time::Duration,
};

use gpui_kit::{Entity, TestAppContext, component::WindowExt as _, test::TestWindowExt as _};
use otterbase_core::{
    ConnectionProfile, Core, Environment, Session,
    catalog::{DataTypeKind, ObjectKind, ObjectName, ObjectRef, RelationKind, RoutineKind},
    parse_url,
};
use otterbase_store::Store;
use uuid::Uuid;

use super::{
    execute, objects,
    table::{self, TableDesigner},
    templates::Template,
    text::{self, DefinitionEditor},
};
use crate::{
    features::query::QueryEditor,
    registry::{Document as _, Registry, TreeNode, commands},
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

const TABLE: ObjectKind = ObjectKind::Relation(RelationKind::Table);

/// A database for one test, whose locks would be in the way of all others.
struct Alone {
    // The session needs it.
    _core: Core,
    session: Session,
    name: String,
}

impl Alone {
    fn create(name: &str) -> Option<(Self, ConnectionProfile)> {
        let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
            eprintln!("skipped: OTTERBASE_TEST_URL is not set");
            return None;
        };
        let core = Core::new().unwrap();
        let session = core.connect(&url).recv_blocking().unwrap().unwrap();
        let name = format!("design_app_{name}_{}", std::process::id());
        block_on(session.fetch(&format!("create database {name}"))).unwrap();
        let mut profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
        profile.params.database = name.clone();
        let this = Self {
            _core: core,
            session,
            name,
        };
        Some((this, profile))
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        let sql = format!("drop database {} with (force)", self.name);
        if let Err(error) = block_on(self.session.fetch(&sql)) {
            eprintln!("{}: {error:?}", self.name);
        }
    }
}

struct Setup {
    app: TestApp,
    id: Uuid,
    session: Session,
    schema: String,
}

impl Setup {
    /// `sql` prepares the schema, which it calls `$s`.
    fn start(name: &str, sql: &str, cx: &mut TestAppContext) -> Option<Self> {
        Self::start_as(Environment::default(), name, sql, cx)
    }

    fn start_as(
        environment: Environment,
        name: &str,
        sql: &str,
        cx: &mut TestAppContext,
    ) -> Option<Self> {
        let Ok(url) = std::env::var("OTTERBASE_TEST_URL") else {
            eprintln!("skipped: OTTERBASE_TEST_URL is not set");
            return None;
        };
        let mut profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
        profile.name = "Live".into();
        profile.environment = environment;
        Some(Self::start_on(profile, name, sql, cx))
    }

    fn start_on(
        profile: ConnectionProfile,
        name: &str,
        sql: &str,
        cx: &mut TestAppContext,
    ) -> Self {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let id = connect_to(&mut app, profile);
        let opened = app.update(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            connections.connection(id).unwrap().open_session()
        });
        let session = opened.recv_blocking().unwrap().unwrap();
        let schema = format!("design_app_{name}_{}", std::process::id());
        let this = Self {
            app,
            id,
            session,
            schema,
        };
        this.sql(&format!("create schema $s; {sql}"));
        this
    }

    fn sql(&self, sql: &str) -> Option<String> {
        let sql = sql.replace("$s", &self.schema);
        let mut last = None;
        // One at a time, as `fetch` prepares them.
        for sql in sql.split("; ").filter(|sql| !sql.trim().is_empty()) {
            let rows = block_on(self.session.fetch(sql)).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
            last = rows.iter().next().and_then(|row| row.string(0));
        }
        last
    }

    fn name(&self, name: &str) -> ObjectName {
        ObjectName::new(self.schema.as_str(), name)
    }

    fn design(&mut self, name: &str) -> Entity<TableDesigner> {
        let (id, name) = (self.id, self.name(name));
        let tab = self
            .app
            .update(|window, cx| table::open(id, name, window, cx));
        self.app.wait(|_, cx| tab.read(cx).design(cx).is_some());
        tab
    }

    /// Types into a field of the designer.
    fn fill(&mut self, tab: &Entity<TableDesigner>, field: &str, text: &str) {
        let (_, column) = field.split_once(' ').unwrap();
        self.app.update(|window, cx| {
            let form = tab.read(cx).form.clone().unwrap();
            form.update(cx, |form, cx| {
                // Only the row one is in has fields.
                let columns = &form.model.design.table.columns;
                let at = columns.iter().position(|c| c.name == column).unwrap();
                form.model.selected = at;
                form.refresh(window, cx);
            });
        });
        self.app.update(|window, cx| {
            let form = tab.read(cx).form.clone().unwrap();
            form.update(cx, |form, cx| form.focus(field, window, cx));
        });
        self.app.input(text);
    }

    /// Waits until the SQL for the last change is there.
    fn plan(&mut self, tab: &Entity<TableDesigner>, has: &str) -> String {
        let mut sql = String::new();
        self.app.wait(|_, cx| {
            let plan = tab.read(cx).pane.read(cx).plan.clone();
            sql = plan.map(|plan| plan.to_string()).unwrap_or_default();
            sql.contains(has)
        });
        sql.replace(&self.schema, "$s")
    }

    fn definition(&mut self, kind: ObjectKind, name: &str) -> Entity<DefinitionEditor> {
        let object = ObjectRef::new(kind, self.name(name));
        self.definition_of(object)
    }

    fn definition_of(&mut self, object: ObjectRef) -> Entity<DefinitionEditor> {
        let id = self.id;
        let tab = self
            .app
            .update(|window, cx| text::open(id, object, window, cx));
        self.app.wait(|_, cx| !value(&tab, cx).is_empty());
        tab
    }

    fn write(&mut self, tab: &Entity<DefinitionEditor>, text: &str) {
        // Nothing can be typed while it is saved and read again.
        self.app.wait(|_, cx| !tab.read(cx).is_locked(cx));
        let text = text.replace("$s", &self.schema);
        self.app.update(|window, cx| {
            let editor = tab.read(cx).editor.clone();
            editor.update(cx, |editor, cx| {
                editor.focus(window, cx);
                editor.set_selected_range(0..editor.value().len(), cx);
            });
        });
        self.app.input(&text);
        self.app.wait(|_, cx| value(tab, cx) == text);
    }

    fn wait_for_dialog(&mut self, is_there: bool) {
        self.app
            .wait(|window, cx| window.has_active_dialog(cx) == is_there);
    }

    fn click(&mut self, id: &'static str) {
        self.app.update(|window, cx| window.click(id, cx));
    }

    /// Runs what the open dialog shows.
    fn agree(&mut self) {
        self.wait_for_dialog(true);
        self.click("ok");
        self.wait_for_dialog(false);
        // It fades out.
        self.app.wait(|window, _| window.try_find("ok").is_none());
    }

    fn finish(self) {
        self.sql("drop schema $s cascade");
    }
}

fn value(tab: &Entity<DefinitionEditor>, cx: &gpui_kit::App) -> String {
    tab.read(cx).editor.read(cx).value().to_string()
}

#[gpui_kit::test]
fn a_table_is_changed_and_changed_back(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key, title text); \
               insert into $s.book values (1, 'Otters')";
    let Some(mut setup) = Setup::start("change", sql, cx) else {
        return;
    };
    let tab = setup.design("book");
    // A rename is a rename, however often one types.
    setup.fill(&tab, "name title", "head");
    setup.fill(&tab, "name title", "heading");
    let sql = setup.plan(&tab, "heading");
    assert_eq!(
        sql.trim(),
        "ALTER TABLE $s.book RENAME COLUMN title TO heading;"
    );
    assert!(setup.app.update(|_, cx| tab.read(cx).closing(cx).is_some()));

    setup
        .app
        .update(|window, cx| tab.update(cx, |tab, cx| tab.step(true, window, cx)));
    assert!(!setup.app.update(|_, cx| tab.read(cx).is_changed));
    setup
        .app
        .update(|window, cx| tab.update(cx, |tab, cx| tab.step(false, window, cx)));
    setup.plan(&tab, "heading");

    setup.app.press("secondary-s");
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    assert_eq!(
        setup.sql("select heading from $s.book").as_deref(),
        Some("Otters")
    );
    assert!(setup.app.update(|_, cx| tab.read(cx).closing(cx).is_none()));

    // The next change is compared with what was just saved.
    setup.app.wait(|_, cx| !tab.read(cx).is_locked(cx));
    setup.fill(&tab, "comment heading", "On the cover");
    let sql = setup.plan(&tab, "On the cover");
    assert!(!sql.contains("RENAME"), "{sql}");
    assert!(setup.app.update(|_, cx| tab.read(cx).theirs.is_none()));
    setup.finish();
}

#[gpui_kit::test]
fn changes_of_others_are_never_overwritten(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key, title text)";
    let Some(mut setup) = Setup::start("others", sql, cx) else {
        return;
    };
    let tab = setup.design("book");
    setup.fill(&tab, "comment title", "On the cover");
    setup.plan(&tab, "On the cover");
    setup.sql("alter table $s.book add column pages int");
    setup.app.press("secondary-s");
    setup.app.wait(|_, cx| tab.read(cx).theirs.is_some());
    let comment = "select col_description('$s.book'::regclass, 2)";
    assert_eq!(setup.sql(comment), None);

    // Saving again changes nothing before one has decided.
    setup.app.press("secondary-s");
    assert_eq!(setup.sql(comment), None);
    setup
        .app
        .update(|window, cx| tab.update(cx, |tab, cx| tab.keep_mine(window, cx)));
    let sql = setup.plan(&tab, "On the cover");
    assert!(!sql.contains("pages"), "{sql}");
    setup.app.press("secondary-s");
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    assert_eq!(setup.sql(comment).as_deref(), Some("On the cover"));
    setup.sql("select pages from $s.book");
    setup.finish();
}

#[gpui_kit::test]
fn a_failed_change_says_so_and_stays(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int, title text); insert into $s.book values (1, null)";
    let Some(mut setup) = Setup::start("fails", sql, cx) else {
        return;
    };
    let tab = setup.design("book");
    setup.fill(&tab, "comment id", "first");
    setup.fill(&tab, "comment title", "second");
    setup.app.update(|window, cx| {
        let form = tab.read(cx).form.clone().unwrap();
        form.update(cx, |form, cx| {
            form.set_flag("not null title", true, window, cx);
        });
    });
    setup.plan(&tab, "SET NOT NULL");
    setup.app.press("secondary-s");
    // It can fail, which is worth a question or not, but it does fail.
    setup.app.wait(|window, cx| {
        window.has_active_dialog(cx) || tab.read(cx).runner.read(cx).error().is_some()
    });
    if setup.app.update(|window, cx| window.has_active_dialog(cx)) {
        setup.app.press("enter");
    }
    setup
        .app
        .wait(|_, cx| tab.read(cx).runner.read(cx).error().is_some());
    let error = setup.app.update(|_, cx| {
        let error = tab.read(cx).runner.read(cx).error().cloned();
        error.unwrap()
    });
    assert!(error.contains("Nothing was changed"), "{error}");
    assert!(setup.app.update(|_, cx| tab.read(cx).is_changed));
    let comment = "select col_description('$s.book'::regclass, 1)";
    assert_eq!(setup.sql(comment), None);
    setup.finish();
}

#[gpui_kit::test]
fn designs_survive_a_restart(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key, title text)";
    let Some(mut setup) = Setup::start("restart", sql, cx) else {
        return;
    };
    let tab = setup.design("book");
    setup.fill(&tab, "name title", "heading");
    setup.plan(&tab, "heading");
    let Setup {
        app,
        session,
        schema,
        id,
    } = setup;
    drop(tab);
    let store = app.quit();

    let mut app = TestApp::start(store, &mut cx.new_app());
    app.wait(|_, cx| shell::active::<TableDesigner>(cx).is_some());
    let tab = app
        .update(|_, cx| shell::active::<TableDesigner>(cx))
        .unwrap();
    app.update(|_, cx| {
        let tab = tab.read(cx);
        assert!(tab.is_changed);
        assert_eq!(tab.design(cx).unwrap().names, ["id", "heading"]);
        assert_eq!(tab.connection(), Some(id));
    });
    let setup = Setup {
        app,
        id,
        session,
        schema,
    };
    setup.finish();
}

#[gpui_kit::test]
fn a_new_table_is_created(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("create", "", cx) else {
        return;
    };
    let (id, schema) = (setup.id, setup.schema.clone());
    let tab = setup
        .app
        .update(|window, cx| table::create(id, &schema, window, cx));
    // One can type the name right away.
    setup.app.input("My “table\"");
    setup.app.update(|window, cx| {
        let form = tab.read(cx).form.clone().unwrap();
        form.update(cx, |form, cx| {
            form.change("test", window, cx, |model| {
                if model.design.table.columns.is_empty() {
                    model.add(table::Page::Columns);
                }
                model.design.names[0] = "Größe".into();
                model.design.table.columns[0].type_name = "integer".into();
            });
        });
    });
    setup.plan(&tab, "Größe");
    setup.app.press("secondary-s");
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    setup.sql("select \"Größe\" from $s.\"My “table\"\"\"");
    setup.finish();
}

#[gpui_kit::test]
fn a_function_is_edited_and_errors_have_a_place(cx: &mut TestAppContext) {
    let sql = "create function $s.twice(n int) returns int language sql as 'select n * 2'";
    let Some(mut setup) = Setup::start("function", sql, cx) else {
        return;
    };
    let mut object = ObjectRef::new(
        ObjectKind::Routine(RoutineKind::Function),
        setup.name("twice"),
    );
    object.detail = Some("integer".into());
    let tab = setup.definition_of(object);
    let body = |body: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION $s.twice(n integer)\nRETURNS integer\nLANGUAGE \
             plpgsql\nAS $$\nBEGIN\n{body}\nEND;\n$$;"
        )
    };
    setup.write(&tab, &body("    RETRUN n * 2;"));
    setup.app.press("secondary-s");
    setup
        .app
        .wait(|_, cx| tab.read(cx).runner.read(cx).error().is_some());
    let line = setup.app.update(|_, cx| {
        let editor = tab.read(cx).editor.read(cx);
        editor.value()[..editor.selected_range().start]
            .lines()
            .count()
    });
    assert_eq!(line, 6);

    setup.write(&tab, &body("    RETURN n * 3;"));
    setup.app.press("secondary-s");
    // Typed too early, so it is neither lost later nor taken for a change.
    setup.app.input("x");
    setup.app.wait(|_, cx| !tab.read(cx).is_locked(cx));
    setup.app.update(|_, cx| {
        let tab = tab.read(cx);
        assert!(!tab.is_changed && tab.theirs.is_none());
    });
    assert_eq!(setup.sql("select $s.twice(2)::text").as_deref(), Some("6"));

    // Somebody else has changed it.
    setup.write(&tab, &body("    RETURN n * 4;"));
    setup.sql("create or replace function $s.twice(n int) returns int language sql as 'select n'");
    setup.app.press("secondary-s");
    setup.app.wait(|_, cx| tab.read(cx).theirs.is_some());
    assert_eq!(setup.sql("select $s.twice(2)::text").as_deref(), Some("2"));
    setup
        .app
        .update(|_, cx| tab.update(cx, |tab, cx| tab.keep_mine(cx)));
    setup.app.press("secondary-s");
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    assert_eq!(setup.sql("select $s.twice(2)::text").as_deref(), Some("8"));
    setup.finish();
}

#[gpui_kit::test]
fn a_view_that_cant_be_replaced_is_made_again(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int, title text); \
               create view $s.titles as select id, title from $s.book; \
               create view $s.outer as select id from $s.titles; \
               comment on view $s.titles is 'kept'";
    let Some(mut setup) = Setup::start("view", sql, cx) else {
        return;
    };
    let tab = setup.definition(ObjectKind::Relation(RelationKind::View), "titles");
    setup.write(
        &tab,
        "CREATE OR REPLACE VIEW $s.titles AS\nSELECT id FROM $s.book;",
    );
    setup.app.press("secondary-s");
    setup.wait_for_dialog(true);
    let columns = "select count(*)::text from information_schema.columns where table_schema = \
                   '$s' and table_name = 'titles'";
    assert_eq!(setup.sql(columns).as_deref(), Some("2"));
    setup.app.press("enter");
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    assert_eq!(setup.sql(columns).as_deref(), Some("1"));
    setup.sql("select id from $s.outer");
    let comment = "select obj_description('$s.titles'::regclass)";
    assert_eq!(setup.sql(comment).as_deref(), Some("kept"));
    setup.finish();
}

#[gpui_kit::test]
fn a_template_becomes_an_object(cx: &mut TestAppContext) {
    let Some(mut setup) = Setup::start("template", "", cx) else {
        return;
    };
    let (id, schema) = (setup.id, setup.schema.clone());
    let tab = setup
        .app
        .update(|window, cx| text::create(id, Template::Function, &schema, None, window, cx))
        .unwrap();
    setup.app.update(|window, cx| {
        tab.update(cx, |tab, cx| tab.save_changes(window, cx));
    });
    setup.app.wait(|_, cx| tab.read(cx).object.is_some());
    assert_eq!(
        setup.sql("select $s.new_function(1)::text").as_deref(),
        Some("2")
    );
    setup.finish();
}

#[gpui_kit::test]
fn tables_are_copied_emptied_and_dropped(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key); insert into $s.book values (1), (2); \
               create view $s.ids as select id from $s.book";
    let Some(mut setup) = Setup::start("objects", sql, cx) else {
        return;
    };
    let (id, book) = (setup.id, setup.name("book"));
    let table = book.clone();
    setup
        .app
        .update(|window, cx| objects::duplicate(id, table, window, cx));
    setup.agree();
    let count = |table: &str| format!("select count(*)::text from $s.{table}");
    assert_eq!(setup.sql(&count("book_copy")).as_deref(), Some("2"));

    let table = book.clone();
    setup
        .app
        .update(|window, cx| objects::truncate(id, table, window, cx));
    setup.agree();
    assert_eq!(setup.sql(&count("book")).as_deref(), Some("0"));
    assert_eq!(setup.sql(&count("book_copy")).as_deref(), Some("2"));

    // The view is in the way until one agrees to drop it, too.
    setup.app.update(|window, cx| {
        objects::drop_object(id, ObjectRef::new(TABLE, book), window, cx);
    });
    setup.wait_for_dialog(true);
    setup.click("ok");
    let there = "select count(*)::text from pg_class where relnamespace = '$s'::regnamespace and \
                 relname in ('book', 'ids')";
    // Until it has failed, nothing in the dialog can be changed.
    setup
        .app
        .wait(|window, _| window.try_find("dismiss").is_some());
    assert_eq!(setup.sql(there).as_deref(), Some("2"));
    setup.click("cascade");
    setup.agree();
    assert_eq!(setup.sql(there).as_deref(), Some("0"));
    setup.finish();
}

#[gpui_kit::test]
fn a_function_is_run_with_a_form(cx: &mut TestAppContext) {
    let sql = "create table $s.sums (n int); \
               create function $s.sum(a int, b int default 5) returns int language sql as \
               'insert into $s.sums values (a + b) returning n'";
    let Some(mut setup) = Setup::start("run", sql, cx) else {
        return;
    };
    let mut object = ObjectRef::new(
        ObjectKind::Routine(RoutineKind::Function),
        setup.name("sum"),
    );
    object.detail = Some("integer, integer".into());
    let id = setup.id;
    setup
        .app
        .update(|window, cx| execute::open(id, object, window, cx));
    setup.wait_for_dialog(true);
    setup.app.input("37");
    setup.app.press("enter");
    setup.app.wait(|_, cx| {
        let query = shell::active::<QueryEditor>(cx);
        query.is_some_and(|query| {
            let text = query.read(cx).editor.read(cx).value();
            text.contains("sum('37'::integer)")
        })
    });
    let count = format!("select max(n)::text from {}.sums", setup.schema);
    let mut result = None;
    for _ in 0..200 {
        let rows = block_on(setup.session.fetch(&count)).unwrap();
        result = rows.iter().next().and_then(|row| row.string(0));
        if result.is_some() {
            break;
        }
        setup.app.pass(Duration::from_millis(20));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(result.as_deref(), Some("42"));
    setup.finish();
}

#[gpui_kit::test]
fn partitions_enums_and_policies(cx: &mut TestAppContext) {
    let sql = "create table $s.log (at date, n int) partition by range (at); \
               create type $s.mood as enum ('good', 'bad'); \
               create table $s.book (id int primary key, mood $s.mood); \
               insert into $s.book values (1, 'bad')";
    let Some(mut setup) = Setup::start("extras", sql, cx) else {
        return;
    };
    let (id, log) = (setup.id, setup.name("log"));
    setup
        .app
        .update(|window, cx| objects::add_partition(id, log, false, window, cx));
    setup.wait_for_dialog(true);
    setup.app.input("log_2025");
    // Past the box for the default partition.
    setup.app.press("tab");
    setup.app.press("tab");
    setup.app.input("'2025-01-01'");
    setup.app.press("tab");
    setup.app.input("'2026-01-01'");
    setup.agree();
    setup.sql("insert into $s.log values ('2025-06-01', 1)");
    let count = "select count(*)::text from $s.log_2025";
    assert_eq!(setup.sql(count).as_deref(), Some("1"));

    // Another name for the type, and rows keep their values.
    let mood = ObjectRef::new(ObjectKind::Type(DataTypeKind::Enum), setup.name("mood"));
    setup
        .app
        .update(|window, cx| objects::edit(id, mood, window, cx));
    setup.wait_for_dialog(true);
    setup.app.input("feeling");
    setup.click("add");
    setup.app.input("great");
    setup.agree();
    setup.sql("select 'great'::$s.feeling");
    let value = "select mood::$s.feeling::text from $s.book";
    assert_eq!(setup.sql(value).as_deref(), Some("bad"));

    let tab = setup.design("book");
    setup.app.update(|window, cx| {
        let form = tab.read(cx).form.clone().unwrap();
        form.update(cx, |form, cx| {
            form.change("test", window, cx, |model| {
                model.page = table::Page::Policies;
                model.add(table::Page::Policies);
                model.design.table.policies[0].name = "own".into();
                model.design.table.policies[0].using = Some("id > 0".into());
                model.design.table.row_security = true;
            });
        });
    });
    setup.plan(&tab, "CREATE POLICY");
    setup.app.press("secondary-s");
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    let policy = "select qual from pg_policies where schemaname = '$s'";
    assert_eq!(setup.sql(policy).as_deref(), Some("(id > 0)"));
    setup.finish();
}

#[gpui_kit::test]
fn production_asks_before_anything_runs(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key, title text)";
    let Some(mut setup) = Setup::start_as(Environment::Production, "guard", sql, cx) else {
        return;
    };
    let tab = setup.design("book");
    setup.fill(&tab, "comment title", "On the cover");
    setup.plan(&tab, "On the cover");
    setup.app.press("secondary-s");
    setup.wait_for_dialog(true);
    let comment = "select col_description('$s.book'::regclass, 2)";
    assert_eq!(setup.sql(comment), None);
    setup.app.press("escape");
    setup.wait_for_dialog(false);
    setup.app.wait(|_, cx| !tab.read(cx).is_locked(cx));
    assert_eq!(setup.sql(comment), None);
    assert!(setup.app.update(|_, cx| tab.read(cx).is_changed));

    setup.app.press("secondary-s");
    setup.wait_for_dialog(true);
    setup
        .app
        .wait(|window, _| window.try_find("run-anyway").is_some());
    setup.click("run-anyway");
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    assert_eq!(setup.sql(comment).as_deref(), Some("On the cover"));
    setup.finish();
}

/// Whoever agrees to SQL that was cut off hasn't seen what runs.
#[gpui_kit::test]
fn sql_that_was_cut_off_is_asked_about_again(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key, title text, note text)";
    let Some(mut setup) = Setup::start_as(Environment::Staging, "long", sql, cx) else {
        return;
    };
    let tab = setup.design("book");
    let drop_column = |setup: &mut Setup, name: &str, comment: String| {
        setup.app.wait(|_, cx| !tab.read(cx).is_locked(cx));
        setup.app.update(|window, cx| {
            let form = tab.read(cx).form.clone().unwrap();
            form.update(cx, |form, cx| {
                form.change("test", window, cx, |model| {
                    let columns = &model.design.table.columns;
                    model.selected = columns.iter().position(|c| c.name == name).unwrap();
                    model.page = table::Page::Columns;
                    model.remove();
                    model.design.table.comment = Some(comment);
                });
            });
        });
        setup.plan(&tab, &format!("DROP COLUMN {name}"));
        setup.app.press("secondary-s");
        setup.wait_for_dialog(true);
    };
    drop_column(&mut setup, "note", "Short".into());
    setup.agree();
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);

    drop_column(&mut setup, "title", "Long".repeat(60_000));
    setup.click("ok");
    setup
        .app
        .wait(|window, _| window.try_find("run-anyway").is_some());
    let comment = "select length(obj_description('$s.book'::regclass))::text";
    assert_eq!(setup.sql(comment).as_deref(), Some("5"));
    setup.click("run-anyway");
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    assert_eq!(setup.sql(comment).as_deref(), Some("240000"));
    setup.finish();
}

/// Quitting would stop a save. And if the table can't be read afterwards, one
/// can still try again.
#[gpui_kit::test]
fn a_save_can_take_a_while(cx: &mut TestAppContext) {
    let sql = "create table $s.book (id int primary key, title text); \
               create view $s.titles as select title from $s.book";
    let Some((_alone, profile)) = Alone::create("slow") else {
        return;
    };
    let mut setup = Setup::start_on(profile, "slow", sql, cx);
    let tab = setup.design("book");
    setup.fill(&tab, "name title", "heading");
    setup.plan(&tab, "heading");
    let another = |setup: &mut Setup| {
        let id = setup.id;
        let opened = setup.app.update(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            connections.connection(id).unwrap().open_session()
        });
        opened.recv_blocking().unwrap().unwrap()
    };
    let (first, second) = (another(&mut setup), another(&mut setup));
    let book = format!("{}.book", setup.schema);
    let lock = |mode: &str| format!("lock table {book} in {mode} mode");
    // Reading goes on under this one, but not renaming.
    block_on(first.fetch("begin")).unwrap();
    block_on(first.fetch(&lock("row exclusive"))).unwrap();
    setup.app.press("secondary-s");
    let waiting = "select count(*)::text from pg_locks \
                   where relation = '$s.book'::regclass and not granted";
    let wait_for = |setup: &mut Setup, count: &str| {
        for _ in 0..500 {
            setup.app.update(|_, _| {});
            if setup.sql(waiting).as_deref() == Some(count) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("nobody waits");
    };
    wait_for(&mut setup, "1");

    setup.app.update(|window, cx| {
        assert!(!tab.read(cx).is_kept(cx));
        let closing = tab.read(cx).closing(cx).unwrap();
        assert!(closing.contains("still being saved"), "{closing}");
        commands::run("app.quit", window, cx);
    });
    // It asks instead.
    setup.wait_for_dialog(true);
    setup.app.press("escape");
    setup.wait_for_dialog(false);

    // Somebody else is next in the queue, before the table is read again.
    let sql = lock("access exclusive");
    let next = std::thread::spawn(move || {
        block_on(second.fetch("begin")).unwrap();
        block_on(second.fetch(&sql)).unwrap();
        second
    });
    wait_for(&mut setup, "2");
    block_on(first.fetch("commit")).unwrap();
    let second = next.join().unwrap();
    setup.app.wait(|_, cx| !tab.read(cx).is_changed);
    // That long it tries by itself.
    std::thread::sleep(Duration::from_secs(5));
    setup.app.wait(|_, cx| tab.read(cx).problem().is_some());
    setup.app.update(|_, cx| {
        let tab = tab.read(cx);
        assert!(tab.is_kept(cx) && tab.closing(cx).is_none());
        // What one types now would be compared with the old table.
        assert!(tab.is_locked(cx));
    });
    block_on(second.fetch("rollback")).unwrap();
    // The object tree may have complained as well, right above the button.
    setup
        .app
        .update(|window, cx| window.clear_notifications(cx));
    // They fade out.
    setup.app.wait(|_, _| true);
    setup.app.pass(Duration::from_secs(1));
    setup.app.wait(|_, _| true);
    setup.click("refresh");
    setup.app.wait(|_, cx| !tab.read(cx).is_locked(cx));
    setup.app.update(|_, cx| {
        let tab = tab.read(cx);
        assert!(tab.problem().is_none());
        let design = tab.design(cx).unwrap();
        assert!(design.names.iter().any(|name| name == "heading"));
    });
    setup.finish();
}

/// There is no designer for them yet. Nothing may lead there, as it would write
/// SQL for Postgres.
fn offers_no_changes(variable: &str, cx: &mut TestAppContext) {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return;
    };
    let mut app = TestApp::start(Store::in_memory(), cx);
    let id = connect_to(&mut app, ConnectionProfile::new(parse_url(&url).unwrap().0));
    app.wait(|_, cx| State::global(cx).catalogs.read(cx).catalog(id).is_some());
    let relation = ObjectKind::Relation;
    let kinds = [
        ObjectKind::Schema,
        TABLE,
        relation(RelationKind::View),
        relation(RelationKind::PartitionedTable),
        ObjectKind::Column,
        ObjectKind::Constraint,
        ObjectKind::ForeignKey,
        ObjectKind::Index,
        ObjectKind::Trigger,
        ObjectKind::Event,
        ObjectKind::Sequence,
        ObjectKind::Routine(RoutineKind::Function),
        ObjectKind::Routine(RoutineKind::Procedure),
    ];
    let mut nodes = vec![TreeNode::Connection(id)];
    nodes.extend(kinds.map(|kind| TreeNode::Object {
        connection: id,
        object: ObjectRef::new(kind, ObjectName::new("test", "t")),
    }));
    let table = ObjectName::new("test", "t");
    app.update(|window, cx| {
        let mut registry = Registry::default();
        super::actions::register(&mut registry);
        assert!(registry.tree_actions.len() > 15);
        for (node, action) in nodes.iter().flat_map(|node| {
            registry
                .tree_actions
                .iter()
                .map(move |action| (node, action))
        }) {
            assert!(!(action.applies)(node, cx), "{}: {node:?}", action.title);
        }
        let commands = Registry::global(cx).commands.iter();
        let mut enabled = commands.map(|c| c.id).zip(commands::enabled(cx));
        assert!(enabled.any(|(id, enabled)| id == "design.new_table" && !enabled));
        // What asks for a name first does nothing at all.
        objects::drop_object(id, ObjectRef::new(TABLE, table.clone()), window, cx);
        objects::new_schema(id, window, cx);
        assert!(!window.has_active_dialog(cx));
        assert!(text::create(id, Template::View, "test", None, window, cx).is_none());
    });
    // A tab could still come from somewhere, and has to say so.
    let (designer, editor) = app.update(|window, cx| {
        let object = ObjectRef::new(relation(RelationKind::View), table.clone());
        (
            table::open(id, table.clone(), window, cx),
            text::open(id, object, window, cx),
        )
    });
    for problem in app.update(|_, cx| [designer.read(cx).problem(), editor.read(cx).problem()]) {
        let problem = problem.unwrap();
        assert!(problem.contains("isn't available for MySQL"), "{problem}");
    }
    let new = app.update(|window, cx| table::create(id, "test", window, cx));
    app.update(|window, cx| new.update(cx, |tab, cx| tab.save_changes(window, cx)));
    app.update(|_, cx| {
        let problem = new.read(cx).problem().unwrap();
        assert!(problem.contains("isn't available for MySQL"), "{problem}");
        assert!(!new.read(cx).runner.read(cx).is_running());
    });
}

#[gpui_kit::test]
fn mysql_offers_no_changes(cx: &mut TestAppContext) {
    offers_no_changes("OTTERBASE_TEST_MYSQL_URL", cx);
}

#[gpui_kit::test]
fn mariadb_offers_no_changes(cx: &mut TestAppContext) {
    offers_no_changes("OTTERBASE_TEST_MARIADB_URL", cx);
}
