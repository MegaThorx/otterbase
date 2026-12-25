//! Edits what consists of SQL: views, routines, triggers, and rules.

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Icon, Selectable as _, h_flex,
        highlighter::{Diagnostic, DiagnosticSeverity},
        input::{Editor, EditorState, InputEvent, RopeExt as _},
        resizable::resizable_panel,
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Dialect,
    catalog::{Catalog, Introspect, ObjectKind, ObjectRef},
    ddl::{
        Baseline, ChangeOptions, DdlWriter, Plan, TextPlan, as_known, definition, place_in_text,
        same_objects, save_text,
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    execute,
    pane::{Pane, review},
    runner::{Failure, Runner, RunnerEvent, Work},
    templates::Template,
};
use crate::{
    features::{
        debugger,
        object::full_name,
        object_tree,
        query::completion::{Provider, Scope},
    },
    registry::{Document, DocumentEvent, Saved},
    shell,
    state::{State, connections::ConnectionsEvent},
    ui::{self, ActiveLook as _, Letters as _, Scene, Tone, menus::Entry, size},
};

/// What Postgres says if something can't be replaced as it is.
const NOT_REPLACED: [&str; 3] = ["42P16", "42P13", "42809"];

/// Shows the definition of an object, in the tab it already has.
pub fn open(
    connection: Uuid,
    object: ObjectRef,
    window: &mut Window,
    cx: &mut App,
) -> Entity<DefinitionEditor> {
    let known = shell::find::<DefinitionEditor>(cx, |tab| {
        tab.connection == Some(connection) && tab.object.as_ref() == Some(&object)
    });
    if let Some(tab) = known {
        shell::show(&tab, window, cx);
        return tab;
    }
    let kept = Kept {
        object: Some(object),
        ..Kept::default()
    };
    shell::open(kept.saved(Some(connection), String::new()), window, cx)
}

/// A new object that starts from a template.
pub fn create(
    connection: Uuid,
    template: Template,
    schema: &str,
    table: Option<&otterbase_core::catalog::ObjectName>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<DefinitionEditor>> {
    let ddl = super::writer(connection, cx)?;
    let text = template.text(ddl, schema, table);
    let kept = Kept {
        opened: Some(text.clone()),
        ..Kept::default()
    };
    Some(shell::open(kept.saved(Some(connection), text), window, cx))
}

/// What comes back after a restart, besides the text.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// `None` for something new.
    object: Option<ObjectRef>,
    /// The text without changes.
    opened: Option<String>,
    /// What the text was made from, only if there are changes.
    pub(super) baseline: Option<Arc<Catalog>>,
}

impl Kept {
    fn saved(self, connection: Option<Uuid>, text: String) -> Saved {
        Saved {
            connection,
            state: serde_json::to_value(self).unwrap_or_default(),
            text,
        }
    }
}

pub struct DefinitionEditor {
    connection: Option<Uuid>,
    pub(super) object: Option<ObjectRef>,
    pub(super) baseline: Option<Arc<Catalog>>,
    opened: SharedString,
    pub editor: Entity<EditorState>,
    pub(super) is_changed: bool,
    /// Saved, but not read again yet.
    is_stale: bool,
    /// Shows the SQL that saving would run.
    preview: bool,
    pane: Entity<Pane>,
    pub runner: Entity<Runner>,
    /// What to do if the object can't be replaced.
    otherwise: Option<Plan>,
    /// What the running plan leaves behind.
    target: Option<ObjectRef>,
    pub(super) theirs: Option<Arc<Catalog>>,
    reading: Reading,
    planning: Option<Task<()>>,
    _events: Vec<Subscription>,
}

enum Reading {
    Offline,
    Now(#[allow(dead_code, reason = "dropping it stops the work")] Task<()>),
    Failed(SharedString),
    Done,
}

impl EventEmitter<DocumentEvent> for DefinitionEditor {}

impl Document for DefinitionEditor {
    const KIND: &'static str = "definition";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kept: Kept = serde_json::from_value(saved.state).unwrap_or_default();
        let this = cx.weak_entity();
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .default_value(saved.text.clone());
            let scope = move |cx: &App| {
                this.read_with(cx, |this, cx| Scope {
                    connection: this.connection,
                    search_path: this.search_path(cx),
                    ..Scope::default()
                })
                .ok()
            };
            Provider::new(scope).attach(&mut editor);
            editor
        });
        let runner = cx.new(|_| Runner::default());
        let connections = State::global(cx).connections.clone();
        let events = vec![
            cx.subscribe(&editor, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited(cx);
                }
            }),
            cx.subscribe_in(&connections, window, |this, _, event, window, cx| {
                if let ConnectionsEvent::Opened(id) = event
                    && this.connection == Some(*id)
                {
                    this.read(window, cx);
                }
            }),
            cx.subscribe_in(&runner, window, Self::ran),
            cx.observe(&runner, |_, _, cx| cx.notify()),
        ];
        let is_kept = !saved.text.is_empty();
        let opened = SharedString::from(kept.opened.unwrap_or_default());
        let mut this = Self {
            connection: saved.connection,
            object: kept.object,
            baseline: kept.baseline,
            is_changed: is_kept && opened != saved.text,
            is_stale: false,
            opened,
            editor,
            preview: false,
            pane: cx.new(|cx| Pane::new(window, cx)),
            runner,
            otherwise: None,
            target: None,
            theirs: None,
            reading: Reading::Offline,
            planning: None,
            _events: events,
        };
        this.read(window, cx);
        this
    }

    fn save(&self, cx: &App) -> Saved {
        let is_new = self.object.is_none();
        let kept = Kept {
            object: self.object.clone(),
            opened: (self.is_changed || is_new).then(|| self.opened.to_string()),
            baseline: self.baseline.clone().filter(|_| self.is_changed),
        };
        let text = match self.is_changed || is_new {
            true => self.editor.read(cx).value().to_string(),
            // It is read again.
            false => String::new(),
        };
        kept.saved(self.connection, text)
    }

    fn title(&self, _: &App) -> SharedString {
        let object = self.object.as_ref();
        let name = object.map_or("New definition", ObjectRef::short_name);
        name.to_owned().into()
    }

    fn icon(&self) -> IconName {
        let object = self.object.as_ref();
        object.map_or(IconName::SquareCode, |object| {
            object_tree::icon_of(object.kind)
        })
    }

    fn closing(&self, cx: &App) -> Option<SharedString> {
        if self.runner.read(cx).is_running() {
            return Some("The changes are still being saved.".into());
        }
        self.is_changed.then(|| match &self.object {
            Some(object) => format!(
                "The changes of the {} “{}” aren't saved.",
                object.kind.label(),
                object.short_name()
            )
            .into(),
            None => "The new object hasn't been created yet.".into(),
        })
    }

    fn is_kept(&self, cx: &App) -> bool {
        // Quitting would stop it.
        !self.runner.read(cx).is_running()
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl DefinitionEditor {
    fn dialect(&self, cx: &App) -> Option<&'static dyn Dialect> {
        super::writer(self.connection?, cx)?;
        ui::dialect(self.connection?, cx)
    }

    fn ddl(&self, cx: &App) -> Option<&'static dyn DdlWriter> {
        super::writer(self.connection?, cx)
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.is_changed = self.editor.read(cx).value() != self.opened;
        self.mark(None, cx);
        self.runner.update(cx, Runner::clear);
        cx.emit(DocumentEvent::Changed);
        cx.notify();
    }

    /// Where names without a schema are looked up.
    fn search_path(&self, cx: &App) -> Arc<[String]> {
        let is_mysql = self.connection.is_some_and(|id| {
            // Only there, the body of an object looks in its own schema.
            super::has(id, cx, |has| !has.engines.is_empty())
        });
        match (is_mysql, &self.object) {
            (true, Some(object)) => [object.name.schema.clone()].into(),
            (true, None) => [].into(),
            _ => ["pg_catalog".into(), "public".into()].into(),
        }
    }

    /// Reads the object, or looks whether it is still the same.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.connection.and_then(|id| super::unavailable(id, cx)) {
            self.reading = Reading::Failed(text);
            return cx.notify();
        }
        let connections = State::global(cx).connections.read(cx);
        let open = self.connection.and_then(|id| connections.connection(id));
        let Some(open) = open.cloned() else {
            self.reading = Reading::Offline;
            return cx.notify();
        };
        let Some(object) = self.object.clone() else {
            self.reading = Reading::Done;
            return cx.notify();
        };
        let pending = open.introspect(Introspect::with_dependents(&object));
        let ddl = open.ddl();
        let baseline = self.baseline.clone();
        let work = cx.spawn_in(window, async move |this, cx| {
            let result = pending.recv().await;
            let result = cx
                .background_spawn(async move {
                    match result {
                        Ok(Ok(catalog)) => {
                            let object = match ddl {
                                Some(ddl) => as_known(ddl, &catalog, object),
                                None => object,
                            };
                            let text = ddl.and_then(|ddl| definition(ddl, &catalog, &object));
                            let is_same = baseline.is_some_and(|old| same_objects(&old, &catalog));
                            Ok((Arc::new(catalog), object, text, is_same))
                        }
                        Ok(Err(error)) => Err(Some(error.message)),
                        Err(_) => Err(None),
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reading = Reading::Done;
                match result {
                    Ok((now, object, text, is_same)) => {
                        this.object = Some(object);
                        this.arrived(now, text, is_same, window, cx);
                    }
                    Err(Some(error)) => this.reading = Reading::Failed(error.into()),
                    Err(None) => this.reading = Reading::Offline,
                }
                cx.notify();
            });
        });
        self.reading = Reading::Now(work);
        cx.notify();
    }

    fn arrived(
        &mut self,
        now: Arc<Catalog>,
        text: Option<String>,
        is_same: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_changed && self.baseline.is_some() {
            if !is_same {
                self.theirs = Some(now);
            }
            return;
        }
        let Some(text) = text else {
            self.reading = Reading::Failed("This doesn't exist any longer.".into());
            return;
        };
        self.theirs = None;
        self.is_stale = false;
        self.baseline = Some(now);
        self.opened = text.into();
        self.is_changed = false;
        let opened = self.opened.clone();
        self.editor.update(cx, |editor, cx| {
            if editor.value() != opened {
                editor.set_value(opened, window, cx);
            }
        });
        cx.emit(DocumentEvent::Changed);
    }

    /// Works out how to save the text, on another thread.
    fn plan(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, TextPlan, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (Some(dialect), Some(ddl)) = (self.dialect(cx), self.ddl(cx)) else {
            return;
        };
        let connections = State::global(cx).connections.read(cx);
        let open = self.connection.and_then(|id| connections.connection(id));
        let options = ChangeOptions {
            major: open.map_or(u32::MAX, |open| open.server().major),
            ..ChangeOptions::default()
        };
        let text = self.editor.read(cx).value();
        let old = self.baseline.clone().zip(self.object.clone());
        let plan = cx.background_spawn(async move {
            let old = old.as_ref().map(|(catalog, object)| (&**catalog, object));
            save_text(dialect, ddl, old, &text, &options)
        });
        self.planning = Some(cx.spawn_in(window, async move |this, cx| {
            let plan = plan.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.planning = None;
                match plan {
                    Ok(plan) => then(this, plan, window, cx),
                    Err(error) => {
                        this.preview = false;
                        this.runner.update(cx, |runner, cx| runner.fail(error, cx));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Nothing can be typed while it is being saved, nor until it has been
    /// read again, which would replace it.
    pub(super) fn is_locked(&self, cx: &App) -> bool {
        self.is_stale || self.planning.is_some() || self.runner.read(cx).is_running()
    }

    fn is_busy(&self, cx: &App) -> bool {
        self.is_stale || self.is_working(cx)
    }

    /// If reading after saving has failed, one can still try again.
    fn is_working(&self, cx: &App) -> bool {
        self.planning.is_some()
            || self.runner.read(cx).is_running()
            || matches!(self.reading, Reading::Now(_))
    }

    fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview = !self.preview;
        if self.preview {
            self.plan(window, cx, |this, plan, window, cx| {
                this.pane.update(cx, |pane, cx| {
                    pane.set(
                        Ok(Rc::new(plan.plan)),
                        "There is nothing to change.",
                        window,
                        cx,
                    );
                });
            });
        }
        cx.notify();
    }

    pub fn save_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let can_save = self.is_changed || self.object.is_none();
        if !can_save || self.is_busy(cx) || self.theirs.is_some() {
            return;
        }
        self.plan(window, cx, |this, text, window, cx| {
            this.otherwise = text.otherwise;
            this.target = Some(text.object);
            let plan = Rc::new(text.plan);
            let drops = !plan.recreated().is_empty();
            let mut warnings = plan.steps.iter().flat_map(|step| &step.warnings);
            if !drops && !warnings.any(otterbase_core::ddl::Warning::is_serious) {
                return this.run(&plan, false, cx);
            }
            this.ask("This has to be dropped and created again", plan, window, cx);
        });
    }

    fn ask(&mut self, title: &str, plan: Rc<Plan>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let connection = self.connection;
        review(
            title.into(),
            "Save",
            connection,
            plan.clone(),
            window,
            cx,
            move |seen, cx| {
                let _ = this.update(cx, |this, cx| this.run(&plan, seen, cx));
            },
        );
    }

    fn run(&mut self, plan: &Plan, seen: bool, cx: &mut Context<Self>) {
        let Some(connection) = self.connection else {
            return;
        };
        let baseline = self.baseline.clone().zip(self.object.as_ref());
        let baseline = baseline.map(|(catalog, object)| Baseline {
            what: Introspect::with_dependents(object),
            catalog,
        });
        let work = Work {
            connection,
            plan: plan.clone(),
            baseline,
            seen,
        };
        self.runner.update(cx, |runner, cx| runner.start(work, cx));
    }

    fn ran(
        &mut self,
        _: &Entity<Runner>,
        event: &RunnerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RunnerEvent::Done => {
                self.object = self.target.take().or_else(|| self.object.clone());
                self.is_changed = false;
                self.is_stale = true;
                self.preview = false;
                // As the server has it now, which may be another way to write it.
                self.read(window, cx);
                cx.emit(DocumentEvent::Changed);
            }
            RunnerEvent::Changed(now) => self.theirs = Some(now.clone()),
            RunnerEvent::Failed(failure) => self.failed(failure, window, cx),
        }
        cx.notify();
    }

    fn failed(&mut self, failure: &Failure, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        let place = failure.sql.as_deref().zip(failure.error.offset);
        let place = place.and_then(|(sql, offset)| place_in_text(&text, sql, offset));
        if let Some(offset) = place {
            self.mark(Some((offset, failure.error.message.clone().into())), cx);
            return;
        }
        let code = failure.error.code.as_deref().unwrap_or_default();
        if NOT_REPLACED.contains(&code)
            && !failure.partly
            && let Some(otherwise) = self.otherwise.take()
        {
            let title = "It can't be replaced as it is. Drop it and create it again?";
            self.ask(title, Rc::new(otherwise), window, cx);
        }
    }

    /// Underlines the word where something is wrong, and goes there.
    fn mark(&mut self, error: Option<(usize, SharedString)>, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            let text = editor.text().clone();
            let Some(diagnostics) = editor.diagnostics_mut() else {
                return;
            };
            if error.is_none() && diagnostics.is_empty() {
                return;
            }
            diagnostics.reset(&text);
            if let Some((offset, message)) = error {
                let offset = text.floor_char_boundary(offset.min(text.len()));
                let word = text.slice(offset..text.len()).chars();
                let word = word.take_while(|c| c.is_alphanumeric() || *c == '_');
                let length = word.map(char::len_utf8).sum::<usize>().max(1);
                let end = text.ceil_char_boundary((offset + length).min(text.len()));
                let range = text.offset_to_position(offset)..text.offset_to_position(end);
                diagnostics
                    .push(Diagnostic::new(range, message).with_severity(DiagnosticSeverity::Error));
                editor.set_selected_range(offset..offset, cx);
            }
            cx.notify();
        });
    }

    pub(super) fn keep_mine(&mut self, cx: &mut Context<Self>) {
        if let Some(now) = self.theirs.take() {
            let object = self.object.clone();
            let ddl = self.ddl(cx);
            let there = object.zip(ddl).and_then(|(o, d)| definition(d, &now, &o));
            match there {
                Some(text) => {
                    self.opened = text.into();
                    self.baseline = Some(now);
                }
                // It is gone, so it would be a new one.
                None => (self.object, self.baseline) = (None, None),
            }
            self.is_changed = true;
            cx.emit(DocumentEvent::Changed);
            cx.notify();
        }
    }

    fn take_theirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theirs = None;
        self.is_changed = false;
        self.read(window, cx);
    }

    fn show_theirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(now), Some(object), Some(ddl)) = (&self.theirs, &self.object, self.ddl(cx))
        else {
            return;
        };
        let text = definition(ddl, now, object);
        let text = text.unwrap_or_else(|| "-- It doesn't exist any longer.".into());
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .default_value(text)
        });
        ui::open_dialog(window, cx, move |dialog, _, cx| {
            dialog.title("What it is now").w(px(760.)).child(
                div()
                    .h(px(420.))
                    .rounded(size(12.))
                    .bg(cx.look().field)
                    .overflow_hidden()
                    .child(
                        Editor::new(&editor)
                            .readonly(true)
                            .bordered(false)
                            .bg(cx.look().field)
                            .h(relative(1.)),
                    ),
            )
        });
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_busy(cx);
        let is_offline = matches!(self.reading, Reading::Offline);
        let can_save = self.is_changed || self.object.is_none();
        let icon = self.icon();
        let connection = self.connection;
        // What stands here isn't there yet, so only what is saved can run.
        let saved = self.object.clone().filter(|_| !self.is_changed && !busy);
        let routine = saved.filter(|object| execute::can_run(object.kind));
        let routine = routine.zip(connection);
        let debugged = routine.clone();
        let debugged = debugged.filter(|(object, id)| debugger::applies(*id, object, cx));
        let can_preview = can_save && !busy;
        let can_read = self.object.is_some() && !self.is_working(cx);
        let has_more = debugged.is_some();
        let this = cx.weak_entity();
        let more = move |_: &mut Window, _: &mut App| {
            let debugged = debugged.clone().map(|(object, connection)| {
                Entry::new("Debug…", "1 run", move |window, cx| {
                    debugger::open(connection, object.clone(), window, cx);
                })
            });
            let this = this.clone();
            let read = can_read.then(|| {
                Entry::new("Refresh", "2 read", move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.read(window, cx));
                })
            });
            debugged.into_iter().chain(read).collect()
        };
        ui::bar()
            .px(size(14.))
            .gap(size(8.))
            .child(
                Icon::new(icon)
                    .size(size(18.))
                    .flex_shrink_0()
                    .text_color(ui::icon_color(&icon, cx)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .part_title()
                    .child(match &self.object {
                        Some(object) => full_name(object).into(),
                        None => self.title(cx),
                    }),
            )
            .map(|bar| match (&self.object, self.is_changed) {
                (None, _) => bar.child(ui::tag("Not created yet", Tone::Key, cx)),
                (_, true) => bar.child(ui::tag("Changed", Tone::Key, cx)),
                (Some(object), false) => bar.child(
                    div()
                        .flex_shrink_0()
                        .body()
                        .text_color(cx.look().quiet)
                        .child(object.kind.label()),
                ),
            })
            .child(ui::gap())
            .when_some(routine, |bar, (object, connection)| {
                bar.child(
                    ui::plain_button("run", "Run…")
                        .icon(IconName::Play)
                        .on_click(move |_, window, cx| {
                            execute::open(connection, object.clone(), window, cx);
                        }),
                )
            })
            .when(self.preview || can_preview, |bar| {
                bar.child(
                    ui::ghost_button("preview", "SQL to run")
                        .selected(self.preview)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_preview(window, cx)),
                        ),
                )
            })
            .when(has_more, |bar| {
                bar.child(ui::menus::more_button("more", more, cx))
            })
            .when(!has_more && can_read, |bar| {
                bar.child(
                    ui::icon_button("refresh", IconName::RefreshCw, "Refresh", cx)
                        .on_click(cx.listener(|this, _, window, cx| this.read(window, cx))),
                )
            })
            .child(
                ui::primary_button(
                    "save",
                    match self.object.is_some() {
                        true => "Save",
                        false => "Create",
                    },
                )
                .disabled(!can_save || busy || is_offline || self.theirs.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.save_changes(window, cx))),
            )
    }

    fn conflict(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.theirs.as_ref()?;
        let button = ui::plain_button;
        Some(
            h_flex()
                .flex_shrink_0()
                .mx(size(12.))
                .mb(size(8.))
                .px(size(14.))
                .py(size(8.))
                .gap(size(8.))
                .rounded(size(12.))
                .bg(cx.look().window)
                .body()
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size(size(16.))
                        .flex_shrink_0()
                        .text_color(cx.look().warning),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child("Somebody else has changed this since you opened it."),
                )
                .child(
                    button("show-theirs", "Show theirs")
                        .on_click(cx.listener(|this, _, window, cx| this.show_theirs(window, cx))),
                )
                .child(
                    button("take-theirs", "Drop mine")
                        .on_click(cx.listener(|this, _, window, cx| this.take_theirs(window, cx))),
                )
                .child(
                    button("keep-mine", "Keep mine")
                        .on_click(cx.listener(|this, _, _, cx| this.keep_mine(cx))),
                ),
        )
    }
}

impl Focusable for DefinitionEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for DefinitionEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_text = self.baseline.is_some() || self.is_changed || self.object.is_none();
        let connect = |cx: &mut Context<Self>| {
            ui::plain_button("connect", "Connect")
                .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
        };
        let view = v_flex()
            .size_full()
            .key_context(super::CONTEXT)
            .child(self.toolbar(cx));
        if !has_text {
            return view.child(match &self.reading {
                Reading::Offline => ui::empty(
                    Scene::Sleep,
                    "Not connected",
                    "This page needs its connection.",
                )
                .child(connect(cx))
                .into_any_element(),
                Reading::Failed(error) => {
                    ui::empty(Scene::Dive, "It can't be edited", error.clone()).into_any_element()
                }
                _ => v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new())
                    .into_any_element(),
            });
        }
        let offline = matches!(self.reading, Reading::Offline)
            .then(|| ui::banner_with("Saving needs the connection.", false, connect(cx), cx));
        let failed = match &self.reading {
            Reading::Failed(error) => Some(ui::banner(error.clone(), true, cx)),
            _ => None,
        };
        let runner = self.runner.read(cx);
        let news = (runner.is_running() || runner.error().is_some())
            .then(|| div().px(size(12.)).pb(size(8.)).child(self.runner.clone()));
        let editor = Editor::new(&self.editor)
            .readonly(self.is_locked(cx))
            .h(relative(1.))
            .bordered(false)
            .aria_label("Definition");
        view.children(offline)
            .children(failed)
            .children(self.conflict(cx))
            .children(news)
            .child(div().flex_1().min_h_0().map(|body| {
                match self.preview {
                    true => {
                        body.child(
                            ui::v_resizable("definition-panels")
                                .child(resizable_panel().child(editor))
                                .child(resizable_panel().size(px(260.)).child(
                                    div().size_full().p(size(12.)).child(self.pane.clone()),
                                )),
                        )
                    }
                    false => body.child(editor),
                }
            }))
    }
}

/// Whether there is a definition to edit.
pub fn has_text(kind: ObjectKind) -> bool {
    otterbase_core::ddl::has_text(kind)
}
