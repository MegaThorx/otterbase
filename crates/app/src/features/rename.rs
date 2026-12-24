//! Gives an object of the database another name, along with the functions and
//! open tabs that name it. Everything that will change is shown first.

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        checkbox::Checkbox,
        dialog::DialogId,
        h_flex,
        input::{Input, InputEvent, InputState, Rope},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Connection, Dialect, QueryError,
    catalog::{Introspect, ObjectKind, ObjectRef},
    rename::{Place, RoutineText},
};
use uuid::Uuid;

use crate::{
    features::{object::ObjectTab, query::QueryEditor},
    guard,
    registry::{Registry, TreeAction, TreeNode},
    shell,
    state::{State, notices},
    ui,
};

pub fn register(registry: &mut Registry) {
    registry.tree_action(TreeAction::new(
        "Rename…",
        "8 edit",
        |node, cx| match node {
            TreeNode::Object { connection, object } => can_rename(*connection, object, cx),
            _ => false,
        },
        |node, window, cx| {
            if let TreeNode::Object { connection, object } = node {
                start(*connection, object.clone(), window, cx);
            }
        },
    ));
}

/// Whether the database has a statement for it. Otherwise the dialog for what
/// describes an object may still know how.
pub fn can_rename(connection: Uuid, object: &ObjectRef, cx: &App) -> bool {
    object.kind != ObjectKind::Schema
        && ui::dialect(connection, cx).is_some_and(|it| it.rename(object, "x").is_some())
}

/// Asks for the new name and shows what changes with it.
pub(super) fn start(
    connection: Uuid,
    object: ObjectRef,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<Rename>> {
    if !can_rename(connection, &object, cx) {
        notices::info(
            "This can't be renamed here",
            "Tables, views, columns, and functions can.",
            cx,
        );
        return None;
    }
    let connections = State::global(cx).connections.read(cx);
    let Some(open) = connections.connection(connection).cloned() else {
        notices::info(
            "Not connected",
            "Connect to the database to rename something in it.",
            cx,
        );
        return None;
    };
    let title = format!("Rename {}", object.short_name());
    let form = cx.new(|cx| Rename::new(open, object, window, cx));
    let name = form.read(cx).name.clone();
    let shown = form.clone();
    let dialog = window.open_dialog(cx, move |dialog, window, _| {
        let form = shown.clone();
        dialog
            .title(title.clone())
            .w(px(760.))
            .child(
                div()
                    .id("rename-form")
                    .max_h((window.viewport_size().height * 0.7).min(px(720.)))
                    .overflow_y_scroll()
                    .child(shown.clone()),
            )
            .footer(ui::dialog_footer("Rename"))
            .on_ok(move |_, window, cx| {
                form.update(cx, |form, cx| form.run(window, cx));
                // It closes when it worked.
                false
            })
    });
    form.update(cx, |form, _| form.dialog = Some(dialog));
    name.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
    ui::hold_focus(window, cx);
    Some(form)
}

/// What was found in one function or tab, and which of it is to change.
struct Group<T> {
    what: T,
    chosen: Vec<bool>,
}

struct Tab {
    editor: Entity<QueryEditor>,
    title: SharedString,
    text: Rope,
    places: Vec<Place>,
}

enum Search {
    Running,
    Failed(SharedString),
    Done,
}

pub(super) struct Rename {
    connection: Connection,
    object: ObjectRef,
    pub(super) name: Entity<InputState>,
    path: Vec<String>,
    routines: Vec<Group<RoutineText>>,
    tabs: Vec<Group<Tab>>,
    search: Search,
    is_running: bool,
    problem: Option<SharedString>,
    dialog: Option<DialogId>,
    _work: Task<()>,
}

fn certain(places: &[Place]) -> Vec<bool> {
    places.iter().map(|place| place.is_certain).collect()
}

/// Whether the functions that will change are still the same, and no other one
/// has come to use the object. Those that only have the name don't matter.
fn is_as_seen(seen: &[(RoutineText, bool)], now: &[RoutineText]) -> bool {
    let mut changing = seen.iter().filter(|(_, changes)| *changes);
    let known = |one: &RoutineText| seen.iter().any(|(old, _)| old == one);
    let uses = |one: &RoutineText| one.places.iter().any(|place| place.is_certain);
    changing.all(|(old, _)| now.contains(old)) && now.iter().all(|one| known(one) || !uses(one))
}

async fn read_routines(
    connection: &Connection,
    object: &ObjectRef,
    path: Vec<String>,
) -> Result<Vec<RoutineText>, QueryError> {
    let found = connection.routines_naming(object, path).recv().await;
    found.unwrap_or_else(|_| Err(QueryError::new("The connection was closed.")))
}

impl Rename {
    fn new(
        connection: Connection,
        object: ObjectRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let old = object.short_name().to_owned();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(old));
        cx.subscribe(&name, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.problem = None;
                cx.notify();
            }
        })
        .detach();
        let work = Self::look(connection.clone(), object.clone(), cx);
        Self {
            connection,
            object,
            name,
            path: Vec::new(),
            routines: Vec::new(),
            tabs: Vec::new(),
            search: Search::Running,
            is_running: false,
            problem: None,
            dialog: None,
            _work: work,
        }
    }

    /// Finds the places in functions and in open tabs.
    fn look(connection: Connection, object: ObjectRef, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let path = match connection.dialect().default_search_path_query() {
                Some(sql) => connection.metadata().fetch(sql).await,
                None => Ok(Default::default()),
            };
            let path = path.map(|rows| -> Vec<String> {
                rows.iter().map(|row| row.text(0).to_owned()).collect()
            });
            let found = match &path {
                Ok(path) => read_routines(&connection, &object, path.clone()).await,
                Err(error) => Err(error.clone()),
            };
            let id = connection.profile().id;
            let searches = cx.update(|cx| {
                let editors = shell::all::<QueryEditor>(cx).into_iter();
                let editors = editors.filter(|editor| editor.read(cx).works_on(id, cx));
                let searches = editors.map(|editor| {
                    let title = editor.read(cx).plain_title();
                    let search = editor.read(cx).places_of(&object, cx);
                    (editor, title, search)
                });
                searches.collect::<Vec<_>>()
            });
            let mut tabs = Vec::new();
            for (editor, title, search) in searches {
                let (text, places) = search.await;
                if !places.is_empty() {
                    tabs.push(Group {
                        chosen: certain(&places),
                        what: Tab {
                            editor,
                            title: title.into(),
                            text,
                            places,
                        },
                    });
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.tabs = tabs;
                this.path = path.unwrap_or_default();
                this.search = match found {
                    Ok(found) => {
                        let groups = found.into_iter().map(|what| Group {
                            chosen: certain(&what.places),
                            what,
                        });
                        this.routines = groups.collect();
                        Search::Done
                    }
                    Err(error) => Search::Failed(error.message.into()),
                };
                cx.notify();
            });
        })
    }

    fn dialect(&self) -> &'static dyn Dialect {
        self.connection.dialect()
    }

    /// The new name as it is written in SQL. `None` if it isn't one.
    fn new_name(&self, cx: &App) -> Option<(String, String)> {
        let name = self.name.read(cx).value().trim().to_owned();
        let is_new = !name.is_empty() && name != self.object.short_name();
        is_new.then(|| (self.dialect().identifier(&name).to_string(), name))
    }

    /// Everything that will run, in this order.
    fn statements(&self, cx: &App) -> Vec<String> {
        let Some((quoted, name)) = self.new_name(cx) else {
            return Vec::new();
        };
        let first = self.dialect().rename(&self.object, &name);
        let routines = self.routines.iter();
        let routines = routines.filter_map(|one| one.what.changed(&one.chosen, &quoted));
        let routines = routines.map(|sql| sql.trim().trim_end_matches(';').to_owned());
        first.into_iter().chain(routines).collect()
    }

    fn fail(&mut self, why: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.is_running = false;
        self.problem = Some(why.into());
        cx.notify();
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running || !matches!(self.search, Search::Done) {
            return;
        }
        let Some((quoted, plain)) = self.new_name(cx) else {
            self.fail("Enter a new name.", cx);
            return;
        };
        self.is_running = true;
        self.problem = None;
        cx.notify();
        let statements = self.statements(cx);
        let sql = match statements.as_slice() {
            [only] => only.clone(),
            // If one fails, the transaction ends with the session.
            all => format!("begin;\n{};\ncommit", all.join(";\n")),
        };
        let (connection, object) = (self.connection.clone(), self.object.clone());
        let path = self.path.clone();
        let seen = self.routines.iter();
        let seen: Vec<_> = seen
            .map(|one| (one.what.clone(), one.chosen.contains(&true)))
            .collect();
        let id = connection.profile().id;
        cx.spawn_in(window, async move |this, cx| {
            let agreed = cx.update(|_, cx| guard::allows_seen(id, &sql, cx));
            let is_agreed = match agreed {
                Ok(agreed) => agreed.await,
                Err(_) => false,
            };
            if !is_agreed {
                let _ = this.update(cx, |this, cx| {
                    this.is_running = false;
                    cx.notify();
                });
                return;
            }
            let result = async {
                // Somebody may have changed a function since it was shown.
                let now = read_routines(&connection, &object, path).await?;
                if !is_as_seen(&seen, &now) {
                    return Ok(false);
                }
                let gone = || QueryError::new("The connection was closed.");
                let session = connection.open_session().recv().await;
                let session = session.map_err(|_| gone())?;
                let session = session.map_err(|error| QueryError::new(error.message))?;
                session.fetch(&sql).await.map(|_| true)
            };
            let result = result.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(true) => this.finish(&quoted, &plain, window, cx),
                Ok(false) => {
                    this.search = Search::Running;
                    this._work = Self::look(this.connection.clone(), this.object.clone(), cx);
                    this.fail(
                        "Nothing was renamed: a function was changed in the meantime. \
                         Look at the list again.",
                        cx,
                    );
                }
                Err(error) => this.fail(format!("Nothing was renamed. {error}"), cx),
            });
        })
        .detach();
    }

    /// The database has the new name: now the tabs and the tree get it.
    fn finish(&mut self, new: &str, plain: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut skipped = Vec::new();
        for tab in &self.tabs {
            let places = tab.what.places.iter().zip(&tab.chosen);
            let edits: Vec<_> = places
                .filter(|(_, chosen)| **chosen)
                .map(|(place, _)| (place.range.clone(), new.to_owned()))
                .collect();
            let done = tab.what.editor.update(cx, |editor, cx| {
                editor.replace_places(&tab.what.text, &edits, window, cx)
            });
            if !done {
                skipped.push(tab.what.title.to_string());
            }
        }
        if !skipped.is_empty() {
            notices::info(
                "Some tabs still have the old name",
                format!("Their text was changed meanwhile: {}", skipped.join(", ")),
                cx,
            );
        }
        let mut schemas = vec![self.object.name.schema.clone()];
        for routine in &self.routines {
            schemas.push(routine.what.routine.name.schema.clone());
        }
        schemas.sort();
        schemas.dedup();
        let id = self.connection.profile().id;
        for tab in shell::all::<ObjectTab>(cx) {
            tab.update(cx, |tab, cx| {
                tab.got_name(id, &self.object, plain, window, cx);
            });
        }
        let catalogs = State::global(cx).catalogs.clone();
        catalogs.update(cx, |catalogs, cx| {
            for schema in schemas {
                catalogs.read(id, Introspect::schema(schema), cx);
            }
        });
        if let Some(dialog) = self.dialog {
            window.defer(cx, move |window, cx| {
                window.close_dialog_by_id(dialog, cx);
            });
        }
    }

    fn places(
        &self,
        group: usize,
        in_tab: bool,
        title: SharedString,
        places: &[Place],
        chosen: &[bool],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (muted, mono) = (theme.muted_foreground, theme.mono_font_family.clone());
        let mark = theme.selection;
        let rows = places.iter().zip(chosen).enumerate();
        let rows = rows.map(|(ix, (place, chosen))| {
            let kind = if in_tab { "tab" } else { "routine" };
            let label = format!("{title}, line {}: {}", place.line, place.text);
            h_flex()
                .gap_2()
                .text_xs()
                .child(
                    Checkbox::new(SharedString::from(format!("{kind}-{group}-{ix}")))
                        .accessibility_label(SharedString::from(label))
                        .checked(*chosen)
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            let chosen = match in_tab {
                                true => this.tabs.get_mut(group).map(|one| &mut one.chosen),
                                false => this.routines.get_mut(group).map(|one| &mut one.chosen),
                            };
                            if let Some(one) = chosen.and_then(|all| all.get_mut(ix)) {
                                *one = *on;
                                cx.notify();
                            }
                        })),
                )
                .child(
                    div()
                        .w(px(52.))
                        .flex_shrink_0()
                        .text_color(muted)
                        .child(format!("line {}", place.line)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .child(StyledText::new(place.text.clone()).with_highlights([(
                            place.mark.clone(),
                            HighlightStyle {
                                background_color: Some(mark),
                                ..Default::default()
                            },
                        )])),
                )
                .when(!place.is_certain, |this| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .text_color(muted)
                            .child("may mean something else"),
                    )
                })
        });
        v_flex()
            .gap_1()
            .child(div().text_sm().child(title.clone()))
            .children(rows)
    }
}

impl Render for Rename {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let note = |text: SharedString| div().text_sm().text_color(muted).child(text);
        let mut groups = Vec::new();
        for (ix, one) in self.routines.iter().enumerate() {
            let title = format!("Function {}", one.what.routine.name).into();
            let places = self.places(ix, false, title, &one.what.places, &one.chosen, cx);
            groups.push(places.into_any_element());
        }
        for (ix, one) in self.tabs.iter().enumerate() {
            let title = format!("Tab {}", one.what.title).into();
            let places = self.places(ix, true, title, &one.what.places, &one.chosen, cx);
            groups.push(places.into_any_element());
        }
        let uses = match &self.search {
            Search::Running => note("Looking for uses…".into()).into_any_element(),
            Search::Failed(why) => {
                ui::banner(format!("The uses can't be found: {why}"), true, cx).into_any_element()
            }
            Search::Done if groups.is_empty() => {
                note("No function and no open tab has this name in its text.".into())
                    .into_any_element()
            }
            Search::Done => v_flex().gap_3().children(groups).into_any_element(),
        };
        let statements = self.statements(cx);
        let mut unseen = String::from(
            "Views, keys, and indexes follow by themselves. Not found are uses in programs \
             outside of the database, and in SQL that functions put together while they run.",
        );
        if self.object.kind == ObjectKind::Column {
            unseen.push_str(
                " Functions that use the column without naming its table, as triggers can, \
                 aren't found either.",
            );
        }
        let is_done = matches!(self.search, Search::Done);
        v_flex()
            .gap_3()
            .child(Input::new(&self.name).aria_label("New name"))
            .children(self.problem.clone().map(|why| ui::banner(why, true, cx)))
            .child(uses)
            .when(is_done && !statements.is_empty(), |this| {
                let sql = format!("{};", statements.join(";\n\n"));
                let together = match statements.len() {
                    1 => "This will run:",
                    _ => "This will run in one transaction:",
                };
                this.child(note(together.into()))
                    .child(ui::code_block(sql.into(), cx))
            })
            .child(note(unseen.into()))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::WindowExt as _};
    use otterbase_core::catalog::{Introspect, ObjectKind, ObjectName, ObjectRef};
    use otterbase_store::Store;
    use uuid::Uuid;

    use super::{Search, start};
    use crate::{
        features::query,
        state::State,
        tests::{self, TestApp},
    };

    fn fetch(app: &mut TestApp, id: Uuid, sql: &str) -> Vec<String> {
        let connections = app.update(|_, cx| State::global(cx).connections.clone());
        let open = app.update(|_, cx| connections.read(cx).connection(id).unwrap().clone());
        let session = open.open_session().recv_blocking().unwrap().unwrap();
        let rows = gpui_kit::block_on(session.fetch(sql)).unwrap();
        rows.iter().map(|row| row.text(0).to_owned()).collect()
    }

    #[gpui_kit::test]
    fn renames_with_functions_and_tabs(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let Some(id) = tests::connect(&mut app) else {
            return;
        };
        let schema = format!("assist_{}", Uuid::new_v4().simple());
        let make = format!(
            "create schema {schema}; create table {schema}.orders (id int, total int);
             create view {schema}.v as select total from {schema}.orders;
             create function {schema}.f(o {schema}.orders) returns setof {schema}.orders
             language plpgsql as $$ declare n int; begin
             -- orders
             select count(*) into n from {schema}.orders;
             execute 'select 1 from {schema}.orders';
             return query select orders.* from {schema}.orders; end $$"
        );
        fetch(&mut app, id, &make);
        let sql = format!("select orders.id from {schema}.orders; select 'orders'");
        let editor = app.update(|window, cx| query::open(&sql, Some(id), window, cx));
        let catalogs = app.update(|_, cx| State::global(cx).catalogs.clone());
        app.update(|_, cx| {
            catalogs.update(cx, |all, cx| {
                all.read(id, Introspect::schema(schema.clone()), cx)
            })
        });
        app.wait(|_, cx| {
            let known = catalogs.read(cx).catalog(id);
            known.is_some_and(|all| all.schema(&schema).is_some_and(|one| one.loaded))
        });
        let name = ObjectName::new(schema.clone(), "orders");
        let object = ObjectRef::new(ObjectKind::Relation(Default::default()), name);
        let form = app
            .update(|window, cx| start(id, object, window, cx))
            .unwrap();
        app.wait(|_, cx| matches!(form.read(cx).search, Search::Done));
        app.input("sales 2");
        app.press("enter");
        app.wait(|window, cx| !window.has_active_dialog(cx));
        let text = app.update(|_, cx| editor.read(cx).sql(cx));
        assert_eq!(
            text,
            format!("select \"sales 2\".id from {schema}.\"sales 2\"; select 'orders'")
        );
        let body =
            format!("select prosrc from pg_proc where pronamespace = '{schema}'::regnamespace");
        let body = fetch(&mut app, id, &body).remove(0);
        assert!(body.contains("-- orders"), "{body}");
        assert!(
            body.contains(&format!("'select 1 from {schema}.orders'")),
            "{body}"
        );
        assert!(body.contains("select \"sales 2\".*"), "{body}");
        assert_eq!(body.matches("sales 2").count(), 3, "{body}");
        fetch(&mut app, id, &format!("drop schema {schema} cascade"));
    }

    #[gpui_kit::test]
    fn keeps_everything_if_the_name_is_taken(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let Some(id) = tests::connect(&mut app) else {
            return;
        };
        let schema = format!("assist_{}", Uuid::new_v4().simple());
        let make = format!(
            "create schema {schema}; create table {schema}.a (id int); \
             create table {schema}.b (id int)"
        );
        fetch(&mut app, id, &make);
        let object = ObjectRef::new(
            ObjectKind::Relation(Default::default()),
            ObjectName::new(schema.clone(), "a"),
        );
        let form = app
            .update(|window, cx| start(id, object, window, cx))
            .unwrap();
        app.wait(|_, cx| matches!(form.read(cx).search, Search::Done));
        app.input("b");
        app.press("enter");
        app.wait(|_, cx| form.read(cx).problem.is_some());
        app.update(|window, cx| {
            let problem = form.read(cx).problem.clone().unwrap();
            assert!(problem.contains("already exists"), "{problem}");
            assert!(window.has_active_dialog(cx));
        });
        let tables = format!(
            "select relname from pg_class where relnamespace = '{schema}'::regnamespace order by 1"
        );
        assert_eq!(fetch(&mut app, id, &tables), ["a", "b"]);
        fetch(&mut app, id, &format!("drop schema {schema} cascade"));
    }

    #[gpui_kit::test]
    fn renames_columns_and_functions(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let Some(id) = tests::connect(&mut app) else {
            return;
        };
        let schema = format!("assist_{}", Uuid::new_v4().simple());
        let make = format!(
            "create schema {schema}; create table {schema}.a (id int, x int);
             create table {schema}.b (id int, x int);
             insert into {schema}.a values (1, 7);
             create function {schema}.f(n int) returns int language plpgsql as $$ begin
             if n = 0 then return (select a.x from {schema}.a); end if;
             return {schema}.f(n - 1) + (select count(b.x) from {schema}.b); end $$"
        );
        fetch(&mut app, id, &make);
        let mut rename = |kind, name: &str, detail: &str, new: &str| {
            let object = ObjectRef::new(kind, ObjectName::new(schema.clone(), name));
            let object = object.with_detail(detail);
            let form = app.update(|window, cx| start(id, object, window, cx));
            let form = form.unwrap();
            app.wait(|_, cx| matches!(form.read(cx).search, Search::Done));
            app.input(new);
            app.press("enter");
            app.wait(|window, cx| !window.has_active_dialog(cx));
        };
        rename(ObjectKind::Column, "a", "x", "y");
        rename(ObjectKind::Routine(Default::default()), "f", "integer", "g");
        // It still works, and calls itself by the new name.
        let sql = format!("select {schema}.g(2)::text");
        assert_eq!(fetch(&mut app, id, &sql), ["7"]);
        let sql = format!(
            "select prosrc from pg_proc where proname = 'g' and pronamespace = '{schema}'::regnamespace"
        );
        let body = fetch(&mut app, id, &sql).remove(0);
        assert!(body.contains("select a.y"), "{body}");
        assert!(body.contains("count(b.x)"), "{body}");
        assert!(body.contains(&format!("{schema}.g(n - 1)")), "{body}");
        fetch(&mut app, id, &format!("drop schema {schema} cascade"));
    }

    /// Names without a schema mean the first one on the path.
    #[gpui_kit::test]
    fn keeps_to_the_right_schema(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let Some(id) = tests::connect(&mut app) else {
            return;
        };
        let one = format!("assist_{}", Uuid::new_v4().simple());
        let two = format!("assist_{}", Uuid::new_v4().simple());
        let body = |schema: &str| {
            format!("language plpgsql as $$ begin perform 1 from {schema}otters; end $$")
        };
        let make = format!(
            "create schema {one}; create schema {two};
             create table {one}.otters (id int); create table {two}.otters (id int);
             create function {one}.plain() returns void {};
             create function {one}.path() returns void set search_path = {one} {};
             create function {one}.full() returns void {}",
            body(""),
            body(""),
            body(&format!("{two}.")),
        );
        fetch(&mut app, id, &make);
        let connection = app.update(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            connections.connection(id).unwrap().clone()
        });
        let table = ObjectKind::Relation(Default::default());
        let object = ObjectRef::new(table, ObjectName::new(two.clone(), "otters"));
        let certain = |path: &[&String]| {
            let path = path.iter().map(|name| (*name).clone()).collect();
            let found = connection.routines_naming(&object, path).recv_blocking();
            let found = found.unwrap().unwrap().into_iter();
            // Others use the same server.
            let found = found.filter(|text| text.routine.name.schema == one);
            let found = found.filter(|text| text.places.iter().any(|place| place.is_certain));
            found.map(|text| text.routine.name.name).collect::<Vec<_>>()
        };
        assert_eq!(certain(&[&one, &two]), ["full"]);
        assert_eq!(certain(&[&two, &one]), ["full", "plain"]);
        fetch(&mut app, id, &format!("drop schema {one}, {two} cascade"));
    }
}
