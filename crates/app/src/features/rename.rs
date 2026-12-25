//! Gives an object of the database another name, along with the functions and
//! open tabs that name it. Everything that will change is shown first.
//!
//! PostgreSQL does it in one transaction. On MySQL and MariaDB every step is
//! final, so a plan does it that puts back what it can, and what goes wrong is
//! told step by step.

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        checkbox::Checkbox,
        dialog::DialogId,
        h_flex,
        input::{EditorState, InputEvent, InputState, Rope},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Connection, Dialect, QueryError,
    catalog::{Introspect, ObjectKind, ObjectRef},
    ddl::{ChangeOptions, DdlWriter, Plan},
    rename::{CodeText, Naming, Place},
};
use uuid::Uuid;

use crate::{
    features::{
        design::{Runner, RunnerEvent, Work, pane::sql_block},
        object::ObjectTab,
        query::{self, QueryEditor},
    },
    guard,
    registry::{Registry, TreeAction, TreeNode},
    shell,
    state::{State, notices},
    ui::{self, ActiveLook as _, Letters as _, NoteKind, size},
};

pub fn register(registry: &mut Registry) {
    registry.tree_action(
        TreeAction::new(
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
        )
        .rare(),
    );
}

/// Whether the database has a statement for it. Otherwise the dialog for what
/// describes an object may still know how.
pub fn can_rename(connection: Uuid, object: &ObjectRef, cx: &App) -> bool {
    object.kind != ObjectKind::Schema
        && (ui::dialect(connection, cx).is_some_and(|it| it.rename(object, "x").is_some())
            || by_plan(connection, cx).is_some() && has_uses(object.kind))
}

/// Set if the server leaves it to us to change all that names an object.
fn by_plan(connection: Uuid, cx: &App) -> Option<&'static dyn DdlWriter> {
    ui::ddl(connection, cx).filter(|ddl| ddl.can_alter() && ddl.unread_code().is_some())
}

/// Whether views or code can name it. The others are renamed where their
/// comment is changed.
fn has_uses(kind: ObjectKind) -> bool {
    matches!(
        kind,
        ObjectKind::Relation(_)
            | ObjectKind::Column
            | ObjectKind::Routine(_)
            | ObjectKind::Sequence
            | ObjectKind::Event
    )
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
    let title = format!(
        "Rename the {} “{}”",
        object.kind.label(),
        object.short_name()
    );
    let form = cx.new(|cx| Rename::new(open, object, window, cx));
    let name = form.read(cx).name.clone();
    let shown = form.clone();
    let dialog = ui::open_dialog(window, cx, move |dialog, window, _| {
        let form = shown.clone();
        dialog
            .title(title.clone())
            .w(px(680.))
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

/// Such as `Trigger checked on shop.orders`.
fn title_of(object: &ObjectRef) -> String {
    let kind = object.kind.label();
    let mut letters = kind.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    let kind: String = first.into_iter().chain(letters).collect();
    match object.kind.is_part() {
        true => format!("{kind} {} on {}", object.short_name(), object.name),
        false => format!("{kind} {}", object.name),
    }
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
    /// What is known about the uses. The texts are in `routines`.
    naming: Naming,
    routines: Vec<Group<CodeText>>,
    tabs: Vec<Group<Tab>>,
    /// Set if a plan has to do it.
    ddl: Option<&'static dyn DdlWriter>,
    runner: Entity<Runner>,
    /// Shows what will run.
    sql: Entity<EditorState>,
    /// What is left after a plan stopped halfway.
    rest: Option<String>,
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
fn is_as_seen(seen: &[(CodeText, bool)], now: &[CodeText]) -> bool {
    let mut changing = seen.iter().filter(|(_, changes)| *changes);
    let known = |one: &CodeText| seen.iter().any(|(old, _)| old == one);
    let uses = |one: &CodeText| one.places.iter().any(|place| place.is_certain);
    changing.all(|(old, _)| now.contains(old)) && now.iter().all(|one| known(one) || !uses(one))
}

async fn read_naming(
    connection: &Connection,
    object: &ObjectRef,
    path: Vec<String>,
) -> Result<Naming, QueryError> {
    let found = connection.naming(object, path).recv().await;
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
        let runner = cx.new(|_| Runner::default());
        cx.subscribe_in(&runner, window, Self::plan_ended).detach();
        cx.observe(&runner, |_, _, cx| cx.notify()).detach();
        let ddl = by_plan(connection.profile().id, cx);
        Self {
            connection,
            object,
            name,
            path: Vec::new(),
            naming: Naming::default(),
            routines: Vec::new(),
            tabs: Vec::new(),
            ddl,
            runner,
            sql: cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("sql")
                    .line_number(false)
            }),
            rest: None,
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
                Ok(path) => read_naming(&connection, &object, path.clone()).await,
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
                    Ok(mut found) => {
                        let texts = std::mem::take(&mut found.texts);
                        let groups = texts.into_iter().map(|what| Group {
                            chosen: certain(&what.places),
                            what,
                        });
                        this.routines = groups.collect();
                        this.naming = found;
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

    /// The steps for servers where a plan does it, or why it can't.
    fn plan(&self, cx: &App) -> Option<Result<Plan, String>> {
        let ddl = self.ddl?;
        let (_, name) = self.new_name(cx)?;
        let mut naming = self.naming.clone();
        naming.texts = self.routines.iter().map(|one| one.what.clone()).collect();
        let chosen: Vec<_> = self.routines.iter().map(|one| one.chosen.clone()).collect();
        let options = ChangeOptions {
            major: self.connection.server().major,
            ..ChangeOptions::default()
        };
        Some(naming.plan(self.dialect(), ddl, &self.object, &name, &chosen, &options))
    }

    /// Whether the server would see no difference between the names.
    fn is_same_there(&self, new: &str) -> bool {
        let exact = match self.object.kind {
            ObjectKind::Relation(_) | ObjectKind::Sequence => {
                self.connection.server().exact_table_names
            }
            // The case of a column can be changed.
            ObjectKind::Column => true,
            _ => false,
        };
        let old = self.object.short_name();
        self.ddl.is_some() && !exact && new.to_lowercase() == old.to_lowercase()
    }

    /// Everything that will run, in this order.
    fn statements(&self, cx: &App) -> Vec<String> {
        let Some((quoted, name)) = self.new_name(cx) else {
            return Vec::new();
        };
        if let Some(plan) = self.plan(cx) {
            let steps = plan.unwrap_or_default();
            let steps = steps.steps.into_iter();
            return steps.map(|step| step.step.sql).collect();
        }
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
        if self.is_same_there(&plain) {
            self.fail("This server sees no difference between the two names.", cx);
            return;
        }
        if self.ddl.is_some() {
            self.run_plan(cx);
            return;
        }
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
                let now = read_naming(&connection, &object, path).await?;
                if !is_as_seen(&seen, &now.texts) {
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
                Ok(true) => this.finish(&quoted, &plain, true, window, cx),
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

    fn run_plan(&mut self, cx: &mut Context<Self>) {
        // After a plan stopped halfway, there is nothing to start again.
        if self.rest.is_some() || self.runner.read(cx).is_running() {
            return;
        }
        let plan = match self.plan(cx) {
            Some(Ok(plan)) => plan,
            Some(Err(why)) => return self.fail(why, cx),
            None => return,
        };
        self.problem = None;
        let work = Work {
            connection: self.connection.profile().id,
            plan,
            baseline: self.naming.baseline.clone(),
            seen: true,
        };
        self.runner.update(cx, |runner, cx| runner.start(work, cx));
        cx.notify();
    }

    fn plan_ended(
        &mut self,
        _: &Entity<Runner>,
        event: &RunnerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((quoted, plain)) = self.new_name(cx) else {
            return;
        };
        match event {
            RunnerEvent::Done => self.finish(&quoted, &plain, true, window, cx),
            RunnerEvent::Changed(_) => {
                self.search = Search::Running;
                self._work = Self::look(self.connection.clone(), self.object.clone(), cx);
                self.fail(
                    "Nothing was renamed: something here was changed in the meantime. \
                     Look at the list again.",
                    cx,
                );
            }
            RunnerEvent::Failed(failure) if failure.partly => {
                let mut plan = self.plan(cx).and_then(Result::ok).unwrap_or_default();
                let is_named = plan.steps[..failure.applied.min(plan.steps.len())]
                    .iter()
                    .any(|step| self.is_rename(&step.step.object, &step.step.sql));
                plan.steps.drain(..failure.applied.min(plan.steps.len()));
                self.rest = Some(plan.to_string());
                if is_named {
                    self.finish(&quoted, &plain, false, window, cx);
                }
                cx.notify();
            }
            RunnerEvent::Failed(_) => {}
        }
    }

    /// Whether the object has its new name after this step.
    fn is_rename(&self, object: &ObjectRef, sql: &str) -> bool {
        match self.object.kind {
            ObjectKind::Relation(_) | ObjectKind::Sequence => sql.contains("RENAME T"),
            ObjectKind::Column => sql.starts_with("ALTER TABLE") && object.name == self.object.name,
            kind => object.kind == kind && object.name != self.object.name,
        }
    }

    /// Opens the steps that haven't run as a script.
    fn open_rest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(rest) = &self.rest {
            let id = self.connection.profile().id;
            query::open(rest, Some(id), window, cx);
            self.close(window, cx);
        }
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog {
            window.defer(cx, move |window, cx| {
                window.close_dialog_by_id(dialog, cx);
            });
        }
    }

    /// The database has the new name: now the tabs and the tree get it.
    fn finish(
        &mut self,
        new: &str,
        plain: &str,
        closes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            schemas.push(routine.what.object.name.schema.clone());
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
        if closes {
            self.close(window, cx);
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
        let look = *cx.look();
        let mono = cx.theme().mono_font_family.clone();
        let rows = places.iter().zip(chosen).enumerate();
        let rows = rows.map(|(ix, (place, chosen))| {
            let kind = if in_tab { "tab" } else { "routine" };
            let label = format!("{title}, line {}: {}", place.line, place.text);
            h_flex()
                .gap(size(8.))
                .min_h(size(24.))
                .small_text()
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
                        .w(size(56.))
                        .flex_shrink_0()
                        .text_color(look.quiet)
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
                                color: Some(look.text),
                                background_color: Some(look.changed),
                                ..Default::default()
                            },
                        )])),
                )
                .when(!place.is_certain, |this| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .text_color(look.quiet)
                            .child("may mean something else"),
                    )
                })
        });
        v_flex()
            .px(size(12.))
            .py(size(10.))
            .gap(size(2.))
            .rounded(size(12.))
            .bg(look.window)
            .child(
                div()
                    .body()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.clone()),
            )
            .children(rows)
    }
}

impl Render for Rename {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet = cx.look().quiet;
        let note = |text: SharedString| div().body().text_color(quiet).child(text);
        let mut groups = Vec::new();
        for (ix, one) in self.routines.iter().enumerate() {
            let title = title_of(&one.what.object).into();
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
                let none = match self.ddl {
                    None => "No function and no open tab has this name in its text.",
                    Some(_) => "No routine, trigger, event, or open tab has this name in its text.",
                };
                note(none.into()).into_any_element()
            }
            Search::Done => v_flex().gap(size(8.)).children(groups).into_any_element(),
        };
        let runner = self.runner.read(cx);
        let has_news = runner.is_running() || runner.error().is_some();
        let statements = self.statements(cx);
        let mut unseen = String::from(match self.ddl {
            None => {
                "Views, keys, and indexes follow by themselves. Not found are uses in programs \
                 outside of the database, and in SQL that functions put together while they run."
            }
            Some(_) => {
                "Keys and indexes follow by themselves, and views are written again. Not found \
                 are uses in programs outside of the database, and in SQL that routines put \
                 together while they run."
            }
        });
        if self.object.kind == ObjectKind::Column && self.ddl.is_none() {
            unseen.push_str(
                " Functions that use the column without naming its table, as triggers can, \
                 aren't found either.",
            );
        }
        let is_done = matches!(self.search, Search::Done) && self.rest.is_none();
        let unread = (!self.naming.unread.is_empty()).then(|| {
            const SHOWN: usize = 5;
            let names = self.naming.unread.iter().take(SHOWN);
            let mut names = names
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            if let Some(more @ 1..) = self.naming.unread.len().checked_sub(SHOWN) {
                names += &format!(", and {more} more");
            }
            let text = format!(
                "This user can't read the text of {names}. If the name is in there, it stays."
            );
            ui::banner(text, false, cx)
        });
        v_flex()
            .gap(size(14.))
            // For the ring around the field with the focus.
            .p(px(4.))
            .child(ui::form_row(
                "New name",
                ui::field(&self.name, cx).aria_label("New name"),
                cx,
            ))
            .children(self.problem.clone().map(|why| ui::banner(why, true, cx)))
            .when(has_news, |this| this.child(self.runner.clone()))
            .when(self.rest.is_some(), |this| {
                this.child(
                    h_flex()
                        .gap(size(8.))
                        .child(note("The other steps are still to do.".into()))
                        .child(ui::plain_button("rest", "Open them in a tab").on_click(
                            cx.listener(|this, _, window, cx| {
                                this.open_rest(window, cx);
                            }),
                        )),
                )
            })
            .children(unread)
            .child(uses)
            .when(is_done && !statements.is_empty(), |this| {
                let sql = match self.plan(cx) {
                    Some(plan) => plan.unwrap_or_default().to_string().trim_end().to_owned(),
                    None => format!("{};", statements.join(";\n\n")),
                };
                let lines = sql.lines().count() as f32;
                let height = (22. * lines + 30.).clamp(60., 200.);
                if self.sql.read(cx).value() != sql {
                    self.sql
                        .update(cx, |editor, cx| editor.set_value(sql, window, cx));
                }
                let together = match (statements.len(), self.ddl) {
                    (1, _) => "This will run:",
                    (_, None) => "This will run in one transaction:",
                    (_, Some(_)) => {
                        "This will run step by step. The server can't take back any of it: if a \
                         step fails, those before it stay."
                    }
                };
                this.child(note(together.into()))
                    .child(sql_block(&self.sql, cx).h(px(height)))
            })
            .child(ui::note(NoteKind::Info, unseen, cx))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::WindowExt as _};
    use otterbase_core::{
        ConnectionProfile,
        catalog::{Introspect, ObjectKind, ObjectName, ObjectRef},
        parse_url,
    };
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
            let found = connection.naming(&object, path).recv_blocking();
            let found = found.unwrap().unwrap().texts.into_iter();
            // Others use the same server.
            let found = found.filter(|text| text.object.name.schema == one);
            let found = found.filter(|text| text.places.iter().any(|place| place.is_certain));
            found.map(|text| text.object.name.name).collect::<Vec<_>>()
        };
        assert_eq!(certain(&[&one, &two]), ["full"]);
        assert_eq!(certain(&[&two, &one]), ["full", "plain"]);
        fetch(&mut app, id, &format!("drop schema {one}, {two} cascade"));
    }

    /// Needs no server. Views follow by themselves, and open tabs along with it.
    #[gpui_kit::test]
    fn renames_in_a_database_file(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.db");
        std::fs::write(&path, "").unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let params = otterbase_core::parse_url(path.to_str().unwrap()).unwrap().0;
        let id = tests::connect_to(&mut app, otterbase_core::ConnectionProfile::new(params));
        let make = "create table otters (id integer primary key, weight real);
            create table dens (id integer primary key, otter_id int references otters);
            create view heavy as select id from otters where weight > 10;
            insert into otters values (1, 12)";
        fetch(&mut app, id, make);
        // The place in the tab is only certain once the column is known.
        let catalogs = app.update(|_, cx| State::global(cx).catalogs.clone());
        app.update(|_, cx| {
            catalogs.update(cx, |all, cx| {
                all.read(id, Introspect::schema("main"), cx);
            });
        });
        app.wait(|_, cx| {
            let known = catalogs.read(cx).catalog(id);
            let otters = ObjectName::new("main", "otters");
            known.is_some_and(|all| all.relation(&otters).is_some())
        });
        let sql = "select o.weight from otters o; select 'otters'";
        let tab = app.update(|window, cx| query::open(sql, Some(id), window, cx));
        let mut rename = |kind, detail: Option<&str>, new: &str| {
            let object = ObjectRef::new(kind, ObjectName::new("main", "otters"));
            let object = match detail {
                Some(detail) => object.with_detail(detail),
                None => object,
            };
            let form = app.update(|window, cx| start(id, object, window, cx));
            let form = form.unwrap();
            app.wait(|_, cx| matches!(form.read(cx).search, Search::Done));
            app.input(new);
            app.press("enter");
            app.wait(|window, cx| !window.has_active_dialog(cx));
        };
        rename(ObjectKind::Column, Some("weight"), "mass");
        rename(ObjectKind::Relation(Default::default()), None, "sea otters");
        assert_eq!(fetch(&mut app, id, "select id from heavy"), ["1"]);
        let key = "select \"table\" from pragma_foreign_key_list('dens')";
        assert_eq!(fetch(&mut app, id, key), ["sea otters"]);
        let text = app.update(|_, cx| tab.read(cx).editor.read(cx).value().to_string());
        assert_eq!(text, "select o.mass from \"sea otters\" o; select 'otters'");
    }

    /// There, a plan does it step by step.
    fn renames_by_plan(variable: &str, cx: &mut TestAppContext) {
        let Ok(url) = std::env::var(variable) else {
            eprintln!("skipped: {variable} is not set");
            return;
        };
        let mut app = TestApp::start(Store::in_memory(), cx);
        let profile = ConnectionProfile::new(parse_url(&url).unwrap().0);
        let id = tests::connect_to(&mut app, profile);
        let schema = "otter_app_rename";
        for sql in [
            format!("drop database if exists {schema}"),
            format!("create database {schema}"),
            format!("create table {schema}.orders (id int primary key, total int)"),
            format!("create table {schema}.other (id int primary key)"),
            format!("insert into {schema}.orders values (1, 5)"),
            format!("create view {schema}.v as select total from {schema}.orders"),
            format!(
                "create function {schema}.f() returns int reads sql data \
                 return (select sum(total) from orders)"
            ),
        ] {
            fetch(&mut app, id, &sql);
        }
        let sql = format!("select orders.id from {schema}.orders; select 'orders'");
        let editor = app.update(|window, cx| query::open(&sql, Some(id), window, cx));
        let catalogs = app.update(|_, cx| State::global(cx).catalogs.clone());
        app.update(|_, cx| {
            catalogs.update(cx, |all, cx| all.read(id, Introspect::schema(schema), cx))
        });
        app.wait(|_, cx| {
            let known = catalogs.read(cx).catalog(id);
            known.is_some_and(|all| all.schema(schema).is_some_and(|one| one.loaded))
        });
        let name = ObjectName::new(schema, "orders");
        let object = ObjectRef::new(ObjectKind::Relation(Default::default()), name);
        let form = app
            .update(|window, cx| start(id, object, window, cx))
            .unwrap();
        app.wait(|_, cx| matches!(form.read(cx).search, Search::Done));
        app.input("other");
        app.press("enter");
        app.wait(|_, cx| form.read(cx).problem.is_some());
        app.update(|_, cx| {
            let problem = form.read(cx).problem.clone().unwrap();
            assert!(problem.contains("is there already"), "{problem}");
        });
        app.press("secondary-a");
        app.input("sales");
        app.press("enter");
        app.wait_or(
            |window, cx| !window.has_active_dialog(cx),
            |_, cx| {
                let form = form.read(cx);
                format!("{:?} {:?}", form.problem, form.runner.read(cx).error())
            },
        );
        let text = app.update(|_, cx| editor.read(cx).sql(cx));
        let new = format!("select sales.id from {schema}.sales; select 'orders'");
        assert_eq!(text, new);
        assert_eq!(fetch(&mut app, id, &format!("select {schema}.f()")), ["5"]);
        let total = format!("select total from {schema}.v");
        assert_eq!(fetch(&mut app, id, &total), ["5"]);
        fetch(&mut app, id, &format!("drop database {schema}"));
    }

    #[gpui_kit::test]
    fn mysql_renames_by_plan(cx: &mut TestAppContext) {
        renames_by_plan("OTTERBASE_TEST_MYSQL_URL", cx);
    }

    #[gpui_kit::test]
    fn mariadb_renames_by_plan(cx: &mut TestAppContext) {
        renames_by_plan("OTTERBASE_TEST_MARIADB_URL", cx);
    }
}
