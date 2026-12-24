//! Edits what consists of SQL: views, routines, triggers, and rules.

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        highlighter::{Diagnostic, DiagnosticSeverity},
        input::{Editor, EditorState, InputEvent, RopeExt as _},
        resizable::{resizable_panel, v_resizable},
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
    ui,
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
        window.open_dialog(cx, move |dialog, _, cx| {
            dialog.title("What it is now").w(px(760.)).child(
                div()
                    .h(px(420.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(cx.theme().radius)
                    .overflow_hidden()
                    .child(
                        Editor::new(&editor)
                            .readonly(true)
                            .bordered(false)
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
        let title = match &self.object {
            Some(object) => format!("{} {}", object.kind.label(), full_name(object)),
            None => "New, not created yet".into(),
        };
        let routine = self
            .object
            .clone()
            .filter(|object| execute::can_run(object.kind));
        let connection = self.connection;
        h_flex()
            .flex_shrink_0()
            .h_10()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(title),
            )
            .when_some(routine.zip(connection), |bar, (object, connection)| {
                let debugged = object.clone();
                let can_debug = debugger::applies(connection, &object, cx);
                bar.when(can_debug, |bar| {
                    bar.child(
                        Button::new("debug")
                            .label("Debug…")
                            .icon(IconName::Bug)
                            .small()
                            .ghost()
                            .disabled(self.is_changed || busy)
                            .on_click(move |_, window, cx| {
                                debugger::open(connection, debugged.clone(), window, cx);
                            }),
                    )
                })
                .child(
                    Button::new("run")
                        .label("Run…")
                        .icon(IconName::Play)
                        .small()
                        .ghost()
                        .disabled(self.is_changed || busy)
                        .on_click(move |_, window, cx| {
                            execute::open(connection, object.clone(), window, cx);
                        }),
                )
            })
            .child(
                Button::new("preview")
                    .label("SQL to run")
                    .small()
                    .ghost()
                    .selected(self.preview)
                    .disabled(!can_save || busy && !self.preview)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_preview(window, cx))),
            )
            .when(self.object.is_some(), |bar| {
                bar.child(
                    Button::new("refresh")
                        .icon(IconName::RefreshCw)
                        .small()
                        .ghost()
                        .tooltip("Read it again")
                        .accessibility_label("Read it again")
                        .disabled(self.is_working(cx))
                        .on_click(cx.listener(|this, _, window, cx| this.read(window, cx))),
                )
            })
            .child(
                Button::new("save")
                    .label(if self.object.is_some() {
                        "Save"
                    } else {
                        "Create"
                    })
                    .small()
                    .primary()
                    .disabled(!can_save || busy || is_offline || self.theirs.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.save_changes(window, cx))),
            )
    }

    fn conflict(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.theirs.as_ref()?;
        let theme = cx.theme();
        let button =
            |id: &'static str, label: &'static str| Button::new(id).label(label).xsmall().outline();
        Some(
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_sm()
                .bg(theme.warning.opacity(0.12))
                .border_b_1()
                .border_color(theme.warning.opacity(0.4))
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
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let message = |text: SharedString| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(muted)
                .child(text)
        };
        let connect = |cx: &mut Context<Self>| {
            Button::new("connect")
                .label("Connect")
                .outline()
                .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
        };
        let view = v_flex()
            .size_full()
            .key_context(super::CONTEXT)
            .child(self.toolbar(cx));
        if !has_text {
            return view.child(match &self.reading {
                Reading::Offline => {
                    message("This tab needs its connection.".into()).child(connect(cx))
                }
                Reading::Failed(error) => message(error.clone()),
                _ => message(SharedString::default()).child(Spinner::new()),
            });
        }
        let line = || {
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_sm()
                .border_b_1()
                .border_color(border)
        };
        let offline = matches!(self.reading, Reading::Offline).then(|| {
            line()
                .text_color(muted)
                .child(div().flex_1().child("Saving needs the connection."))
        });
        let offline = offline.map(|line| line.child(connect(cx).xsmall()));
        let failed = match &self.reading {
            Reading::Failed(error) => Some(ui::banner(error.clone(), true, cx)),
            _ => None,
        };
        let runner = self.runner.read(cx);
        let news = (runner.is_running() || runner.error().is_some())
            .then(|| line().child(self.runner.clone()));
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
                    true => body.child(
                        v_resizable("definition-panels")
                            .child(resizable_panel().child(editor))
                            .child(resizable_panel().size(px(260.)).child(self.pane.clone())),
                    ),
                    false => body.child(editor),
                }
            }))
    }
}

/// Whether there is a definition to edit.
pub fn has_text(kind: ObjectKind) -> bool {
    otterbase_core::ddl::has_text(kind)
}
