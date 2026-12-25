//! The tab: the code with its breakpoints, and what is known where it stands.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Sizable as _, h_flex,
        input::{
            Editor, EditorState, InputHitArea, Position, TextDecoration, TextDecorationCollection,
        },
        resizable::{h_resizable, resizable_panel, v_resizable},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Connection, QueryError,
    catalog::{Introspect, ObjectRef},
    debug::{
        Breakpoint, CallEnd, Command, Debugger, Debugging, Event, Launch, Plan, Readiness, Source,
        Stop,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    marks::{self, Marks},
    output::{Kind, Output},
    variables::Row,
};
use crate::{
    guard,
    registry::{Document, DocumentEvent, Saved, commands},
    state::{State, connections::ConnectionsEvent},
    ui::{self, ActiveLook as _, Letters as _, NoteKind, Scene, menus::Entry, size},
};

/// Rows of a result that are shown.
const PAGE: usize = 500;

/// A step that takes longer than this no longer stands where the marks say.
const STALE_AFTER: Duration = Duration::from_millis(500);

enum Stage {
    Offline,
    Loading,
    Failed(SharedString),
    /// The server can't debug yet.
    Setup(Readiness),
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Waiting,
    Running,
    Stopped,
    /// The call is over, and its changes wait for a decision.
    Undecided,
    Ending,
}

struct Run {
    debugging: Debugging,
    phase: Phase,
    /// It debugs the calls of others.
    waits: bool,
    _reader: Task<()>,
}

/// The breakpoints in one routine, as they are saved. The number of a routine
/// may mean another one after a while, so its name has to fit as well.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Kept {
    routine: u32,
    name: String,
    lines: BTreeSet<usize>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SavedState {
    object: Option<ObjectRef>,
    breakpoints: Vec<Kept>,
}

pub(super) fn state(object: &ObjectRef, breakpoints: &[Kept]) -> Value {
    json!({ "object": object, "breakpoints": breakpoints })
}

pub struct DebuggerTab {
    connection: Option<Uuid>,
    object: Option<ObjectRef>,
    stage: Stage,
    loading: Task<()>,
    /// The number of the routine this tab is about.
    routine: u32,
    sources: BTreeMap<u32, Source>,
    /// The routine whose code is on show.
    shown: u32,
    /// Those that were saved, until the code is there.
    kept: Vec<Kept>,
    breakpoints: BTreeSet<Breakpoint>,
    marks: Marks,
    pub(super) editor: Entity<EditorState>,
    run: Option<Run>,
    /// For doing the same again.
    pub(super) last: Option<(Launch, bool)>,
    pub(super) stop: Option<Stop>,
    /// A caller whose code is on show, but whose variables can't be read.
    pub(super) looked_at: Option<usize>,
    /// It has gone on since, and nobody knows where it is.
    pub(super) is_stale: bool,
    aging: Task<()>,
    /// One more step was asked for before the last one was over.
    has_queued: bool,
    pub(super) error: Option<(SharedString, Option<Breakpoint>)>,
    note: SharedString,
    pub(super) rows: Vec<Row>,
    /// Marks the text of the line where it stands.
    standing: TextDecorationCollection,
    pub(super) selected: Option<usize>,
    pub(super) scroll: UniformListScrollHandle,
    pub(super) list_focus: FocusHandle,
    pub(super) output: Entity<Output>,
}

impl EventEmitter<DocumentEvent> for DebuggerTab {}

impl Document for DebuggerTab {
    const KIND: &'static str = "debugger";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state: SavedState = serde_json::from_value(saved.state).unwrap_or_default();
        let marks = Marks::default();
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .line_number(true);
            editor.create_line_decorations_collection(std::rc::Rc::new(marks.clone()), cx);
            editor
        });
        let standing = editor.update(cx, |editor, cx| {
            editor.create_decorations_collection(Vec::new(), cx)
        });
        let connections = State::global(cx).connections.clone();
        cx.subscribe_in(
            &connections,
            window,
            |this, _, event, window, cx| match event {
                ConnectionsEvent::Closed { id, .. } if this.connection == Some(*id) => {
                    this.disconnected(cx);
                }
                ConnectionsEvent::Opened(id)
                    if this.connection == Some(*id) && matches!(this.stage, Stage::Offline) =>
                {
                    this.load(false, window, cx);
                }
                _ => {}
            },
        )
        .detach();
        let mut this = Self {
            connection: saved.connection,
            object: state.object,
            stage: Stage::Offline,
            loading: Task::ready(()),
            routine: 0,
            sources: BTreeMap::new(),
            shown: 0,
            kept: state.breakpoints,
            breakpoints: BTreeSet::new(),
            marks,
            editor,
            run: None,
            last: None,
            stop: None,
            looked_at: None,
            is_stale: false,
            aging: Task::ready(()),
            has_queued: false,
            error: None,
            note: SharedString::default(),
            rows: Vec::new(),
            standing,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle(),
            output: cx.new(|_| Output::new()),
        };
        this.load(false, window, cx);
        this
    }

    fn save(&self, _: &App) -> Saved {
        let object = self.object.as_ref();
        Saved {
            connection: self.connection,
            state: object.map_or(Value::Null, |object| state(object, &self.keep())),
            ..Saved::default()
        }
    }

    fn title(&self, _: &App) -> SharedString {
        let name = self.object.as_ref().map(|object| &object.name.name);
        name.map_or("Debugger".into(), |name| format!("Debug {name}").into())
    }

    fn icon(&self) -> IconName {
        IconName::Bug
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }

    fn closing(&self, _: &App) -> Option<SharedString> {
        let run = self.run.as_ref()?;
        let text = match (run.phase, run.waits) {
            (Phase::Ending, _) | (Phase::Waiting, _) => return None,
            (Phase::Undecided, _) => "What the call did to the database is undone.",
            (_, true) => "The session that called goes on without the debugger.",
            (_, false) => match &self.last {
                Some((
                    Launch::Call {
                        in_transaction: false,
                        ..
                    },
                    _,
                )) => "The call is stopped. What it has committed stays.",
                _ => "The call is stopped, and what it did to the database is undone.",
            },
        };
        Some(text.into())
    }

    fn is_kept(&self, cx: &App) -> bool {
        self.closing(cx).is_none()
    }
}

/// What a tab needs to know about its routine.
struct Known {
    readiness: Readiness,
    /// `None` if the server isn't ready.
    source: Option<Source>,
    others: Vec<(Source, BTreeSet<usize>)>,
}

async fn read(
    connection: &Connection,
    debugger: &dyn Debugger,
    object: &ObjectRef,
    kept: &[Kept],
) -> Result<Known, QueryError> {
    let session = connection.metadata();
    let gone = || QueryError::new("The routine isn't there any longer.");
    let readiness = debugger.readiness(session).await?;
    let mut known = Known {
        source: None,
        others: Vec::new(),
        readiness,
    };
    if !known.readiness.is_ready() {
        return Ok(known);
    }
    let pending = connection.introspect(Introspect::object(object));
    let catalog = pending
        .recv()
        .await
        .map_err(|_| QueryError::new("The connection was closed."))??;
    let signature = object.detail.as_deref().unwrap_or_default();
    let routine = catalog
        .schema(&object.name.schema)
        .and_then(|schema| schema.routine(object.kind, &object.name.name, signature))
        .ok_or_else(gone)?;
    if !debugger.can_debug(routine) {
        return Err(QueryError::new(
            "Only functions and procedures in PL/pgSQL can be debugged.",
        ));
    }
    let id = routine.id;
    known.source = Some(debugger.source(session, id).await?.ok_or_else(gone)?);
    for other in kept.iter().filter(|other| other.routine != id) {
        if let Some(source) = debugger.source(session, other.routine).await?
            && source.name == other.name
        {
            known.others.push((source, other.lines.clone()));
        }
    }
    Ok(known)
}

impl DebuggerTab {
    pub fn is_for(&self, connection: Uuid, object: &ObjectRef) -> bool {
        self.connection == Some(connection) && self.object.as_ref() == Some(object)
    }

    pub(super) fn target(&self) -> Option<(Uuid, ObjectRef)> {
        self.connection.zip(self.object.clone())
    }

    pub(super) fn open_connection(&self, cx: &App) -> Option<Connection> {
        let connections = State::global(cx).connections.read(cx);
        connections.connection(self.connection?).cloned()
    }

    pub fn can_start(&self) -> bool {
        self.run.is_none()
    }

    pub fn is_active(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.phase != Phase::Ending)
    }

    fn phase(&self) -> Option<Phase> {
        self.run.as_ref().map(|run| run.phase)
    }

    pub fn is_stopped(&self) -> bool {
        self.phase() == Some(Phase::Stopped)
    }

    pub fn can_step_out(&self) -> bool {
        self.is_stopped() && self.stop.as_ref().is_some_and(|stop| stop.can_step_out)
    }

    pub fn has_source(&self) -> bool {
        self.sources.contains_key(&self.shown)
    }

    fn keep(&self) -> Vec<Kept> {
        if self.sources.is_empty() {
            return self.kept.clone();
        }
        let mut kept: BTreeMap<u32, Kept> = BTreeMap::new();
        for at in &self.breakpoints {
            if let Some(source) = self.sources.get(&at.routine) {
                let entry = kept.entry(at.routine).or_insert_with(|| Kept {
                    routine: at.routine,
                    name: source.name.clone(),
                    lines: BTreeSet::new(),
                });
                entry.lines.insert(at.line);
            }
        }
        kept.into_values().collect()
    }

    // --- Reading the routine ---

    /// Reads whether the server can debug, and the code. Asks for the
    /// arguments after that if `ask`.
    pub(super) fn load(&mut self, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((connection, object)) = self.open_connection(cx).zip(self.object.clone()) else {
            self.stage = Stage::Offline;
            return cx.notify();
        };
        let Some(debugger) = connection.driver().debugger() else {
            self.stage = Stage::Failed("There is no debugger for this kind of database.".into());
            return cx.notify();
        };
        let kept = self.keep();
        if self.sources.is_empty() {
            self.stage = Stage::Loading;
        }
        self.loading = cx.spawn_in(window, async move |this, cx| {
            let known = read(&connection, debugger, &object, &kept).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match known {
                    Ok(known) => this.take(known, &kept, window, cx),
                    Err(error) => this.stage = Stage::Failed(error.message.into()),
                }
                if ask && matches!(this.stage, Stage::Ready) {
                    this.show_dialog(window, cx);
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn take(&mut self, known: Known, kept: &[Kept], window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = known.source else {
            self.stage = Stage::Setup(known.readiness);
            return;
        };
        self.stage = Stage::Ready;
        // The same routine may have been made anew, with another number.
        let own = kept
            .iter()
            .filter(|kept| kept.routine == source.id || kept.name == source.name);
        let lines = own.flat_map(|kept| kept.lines.clone()).collect();
        self.sources.clear();
        self.breakpoints.clear();
        self.routine = source.id;
        let id = source.id;
        for (source, lines) in known.others.into_iter().chain([(source, lines)]) {
            let lines = lines.intersection(&source.lines);
            let routine = source.id;
            self.breakpoints.extend(lines.map(|line| Breakpoint {
                routine,
                line: *line,
            }));
            self.sources.insert(routine, source);
        }
        self.show_code(id, None, true, window, cx);
        cx.emit(DocumentEvent::Changed);
    }

    /// Shows the code of a routine, and brings a line into view.
    fn show_code(
        &mut self,
        routine: u32,
        line: Option<usize>,
        is_new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.sources.get(&routine).map(|source| source.text.clone());
        let is_other = is_new || self.shown != routine;
        self.shown = routine;
        self.editor.update(cx, |editor, cx| {
            if is_other {
                self.selected = None;
                editor.set_value(text.unwrap_or_default(), window, cx);
            }
            if let Some(line) = line {
                let position = Position::new(line.saturating_sub(1) as u32, 0);
                editor.set_cursor_position(position, window, cx);
            }
        });
        self.mark(cx);
    }

    /// Brings the marks beside the lines up to date.
    fn mark(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown;
        let mut marked = self.marks.0.borrow_mut();
        let here = self.breakpoints.iter().filter(|at| at.routine == shown);
        marked.breakpoints = here.map(|at| at.line).collect();
        marked.current = None;
        marked.caller = None;
        let error = self.error.as_ref().and_then(|(_, at)| *at);
        marked.error = error.filter(|at| at.routine == shown).map(|at| at.line);
        if let Some(stop) = self.stop.as_ref().filter(|_| !self.is_stale) {
            let ix = self.looked_at.unwrap_or(stop.frame);
            let frame = stop.frames.get(ix).filter(|frame| frame.routine == shown);
            let line = frame.map(|frame| frame.line);
            match ix {
                0 => marked.current = line,
                _ => marked.caller = line,
            }
        }
        let standing = marked.standing(cx);
        drop(marked);
        let text = self.sources.get(&shown).map(|source| source.text.as_str());
        let decoration = standing.and_then(|(line, color)| {
            let range = marks::words(text?, line)?;
            let style = HighlightStyle {
                background_color: Some(color),
                ..HighlightStyle::default()
            };
            Some(TextDecoration::new(range, style))
        });
        self.standing.set(decoration.into_iter().collect(), cx);
        self.editor.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    // --- Breakpoints ---

    pub fn toggle_at_cursor(&mut self, cx: &mut Context<Self>) {
        let line = self.editor.read(cx).cursor_position().line as usize + 1;
        self.toggle(line, cx);
    }

    /// On this line, or the next that has a statement.
    pub(super) fn toggle(&mut self, line: usize, cx: &mut Context<Self>) {
        let routine = self.shown;
        let Some(source) = self.sources.get(&routine) else {
            return;
        };
        let Some(line) = source.lines.range(line..).next().copied() else {
            return;
        };
        let at = Breakpoint { routine, line };
        if !self.breakpoints.remove(&at) {
            self.breakpoints.insert(at);
        }
        self.send(Command::SetBreakpoints(self.breakpoints.clone()));
        self.mark(cx);
        cx.emit(DocumentEvent::Changed);
    }

    #[cfg(test)]
    pub fn is_undecided(&self) -> bool {
        self.phase() == Some(Phase::Undecided)
    }

    #[cfg(test)]
    pub fn breakpoints(&self) -> Vec<usize> {
        self.breakpoints.iter().map(|at| at.line).collect()
    }

    #[cfg(test)]
    pub fn marked(&self) -> std::cell::Ref<'_, super::marks::Marked> {
        self.marks.0.borrow()
    }

    /// A click beside the text, not in it.
    fn clicked(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        let hit = self.editor.read(cx).hit_test(event.position);
        if let Some(hit) = hit
            && matches!(hit.area, InputHitArea::Gutter { .. })
            && let Some(row) = hit.row
        {
            self.toggle(row + 1, cx);
            self.editor.focus_handle(cx).focus(window, cx);
            cx.stop_propagation();
        }
    }

    // --- Running ---

    pub(super) fn send(&self, command: Command) {
        if let Some(run) = &self.run {
            run.debugging.send(command);
        }
    }

    /// Runs the call, or waits for one. The guard asks first if the user
    /// hasn't `seen` the statement just now.
    pub(super) fn start(
        &mut self,
        launch: Launch,
        stop_at_first: bool,
        seen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.open_connection(cx).filter(|_| self.can_start()) else {
            return;
        };
        let id = connection.profile().id;
        let allowed = match &launch {
            Launch::Call { sql, .. } if seen => guard::allows_seen(id, sql, cx),
            Launch::Call { sql, .. } => guard::allows(id, sql, cx),
            Launch::Wait => Task::ready(true),
        };
        cx.spawn_in(window, async move |this, cx| {
            if allowed.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.started(&connection, launch, stop_at_first, window, cx);
                });
            }
        })
        .detach();
    }

    fn started(
        &mut self,
        connection: &Connection,
        launch: Launch,
        stop_at_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let debugger = connection.driver().debugger();
        let Some(debugger) = debugger.filter(|_| self.can_start()) else {
            return;
        };
        self.output.update(cx, Output::clear);
        self.error = None;
        self.note = SharedString::default();
        self.forget_stop();
        self.last = Some((launch.clone(), stop_at_first));
        let waits = launch == Launch::Wait;
        let debugging = debugger.start(
            connection,
            Plan {
                routine: self.routine,
                launch,
                breakpoints: self.breakpoints.clone(),
                stop_at_first,
                page: PAGE,
            },
        );
        let events = debugging.events();
        let reader = cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = events.recv().await {
                // Everything that has arrived is applied before the next frame.
                let mut batch = vec![first];
                batch.extend(std::iter::from_fn(|| events.try_recv().ok()).take(64));
                let applied = this.update_in(cx, |this, window, cx| {
                    for event in batch {
                        this.apply(event, window, cx);
                    }
                });
                if applied.is_err() {
                    return;
                }
            }
        });
        self.run = Some(Run {
            debugging,
            phase: Phase::Starting,
            waits,
            _reader: reader,
        });
        self.show_code(self.routine, None, false, window, cx);
        self.editor.focus_handle(cx).focus(window, cx);
    }

    fn forget_stop(&mut self) {
        self.stop = None;
        self.looked_at = None;
        self.is_stale = false;
        self.has_queued = false;
        self.aging = Task::ready(());
        self.arrange();
    }

    fn set_phase(&mut self, phase: Phase) {
        if let Some(run) = &mut self.run
            && run.phase != Phase::Ending
        {
            run.phase = phase;
        }
    }

    /// Whether a step counts now. Whoever presses the key twice wants two
    /// steps, also if the first isn't over yet.
    pub fn can_step(&self) -> bool {
        let goes_on = self.phase() == Some(Phase::Running) && self.stop.is_some();
        self.is_stopped() || goes_on && !self.is_stale && !self.has_queued
    }

    pub fn go(&mut self, step: Command, cx: &mut Context<Self>) {
        if !self.can_step() {
            return;
        }
        self.has_queued = !self.is_stopped();
        self.send(step);
        self.set_phase(Phase::Running);
        cx.notify();
    }

    fn goes_on(&mut self, cx: &mut Context<Self>) {
        self.set_phase(Phase::Running);
        self.has_queued = false;
        // Steps are quick, and flickering would only disturb.
        self.aging = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STALE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                this.is_stale = this.phase() == Some(Phase::Running);
                this.mark(cx);
            });
        });
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = &mut self.run {
            run.debugging.stop();
            run.phase = Phase::Ending;
            cx.notify();
        }
    }

    fn disconnected(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Offline;
        if self.run.take().is_some() {
            self.note = "The connection was closed.".into();
        }
        self.forget_stop();
        self.mark(cx);
    }

    pub(super) fn select_frame(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stop) = self.stop.as_ref().filter(|_| self.is_stopped()) else {
            return;
        };
        let Some(frame) = stop.frames.get(ix).cloned() else {
            return;
        };
        self.looked_at = (!frame.is_readable).then_some(ix);
        if frame.is_readable && stop.frame != ix {
            self.send(Command::SelectFrame(ix));
        }
        self.show_code(frame.routine, Some(frame.line), false, window, cx);
    }

    fn say(&self, kind: Kind, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.output
            .update(cx, |output, cx| output.say(kind, text, cx));
    }

    fn apply(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Waiting => {
                self.set_phase(Phase::Waiting);
                self.forget_stop();
                self.mark(cx);
            }
            Event::Attached(caller) => {
                self.set_phase(Phase::Running);
                self.error = None;
                let program = match caller.program.as_str() {
                    "" => "an unnamed program",
                    program => program,
                };
                let text = format!(
                    "Called by {} from {program}, process {}: {}",
                    caller.user, caller.pid, caller.statement
                );
                self.say(Kind::Plain, text, cx);
            }
            Event::Running => self.goes_on(cx),
            // The variables follow a moment later.
            Event::Reached(at) => {
                if let Some(stop) = &mut self.stop
                    && let Some(frame) = stop.frames.first_mut()
                    && frame.routine == at.routine
                    && stop.frame == 0
                {
                    frame.line = at.line;
                    self.is_stale = false;
                    self.looked_at = None;
                    self.show_code(at.routine, Some(at.line), false, window, cx);
                }
            }
            Event::Source(source) => {
                self.sources.insert(source.id, source);
            }
            Event::Stopped(stop) => {
                self.set_phase(Phase::Stopped);
                self.is_stale = false;
                self.looked_at = None;
                let place = stop.frames.get(stop.frame);
                let place = place.map(|frame| (frame.routine, frame.line));
                self.stop = Some(stop);
                self.arrange();
                if let Some((routine, line)) = place {
                    self.show_code(routine, Some(line), false, window, cx);
                }
            }
            Event::Refused(why) => self.say(Kind::Warning, why, cx),
            Event::Query(event) => self
                .output
                .update(cx, |output, cx| output.apply(event, window, cx)),
            Event::CallEnded(end) => self.call_ended(end, window, cx),
            Event::Ended(reason) => {
                let was_undecided = self.phase() == Some(Phase::Undecided);
                self.run = None;
                self.forget_stop();
                if let Some(reason) = reason {
                    self.say(Kind::Error, reason.clone(), cx);
                    self.error = Some((reason.into(), None));
                    if was_undecided {
                        self.note = SharedString::default();
                    }
                }
                self.mark(cx);
            }
        }
        cx.notify();
    }

    fn call_ended(&mut self, end: CallEnd, window: &mut Window, cx: &mut Context<Self>) {
        let was_stopped_by_user = self.phase() == Some(Phase::Ending);
        self.forget_stop();
        let waits = self.run.as_ref().is_some_and(|run| run.waits);
        if let Some(error) = end.error.filter(|_| !was_stopped_by_user) {
            let place = end.place.and_then(|at| {
                let name = &self.sources.get(&at.routine)?.name;
                Some(format!(", line {} of {name}", at.line))
            });
            let text = format!("{}{}", error.message, place.unwrap_or_default());
            self.say(Kind::Error, text.clone(), cx);
            self.error = Some((text.into(), end.place));
            if let Some(at) = end.place {
                self.show_code(at.routine, Some(at.line), false, window, cx);
            }
            self.note = "The call failed, so what it did is undone.".into();
        } else {
            let text = match (waits, end.has_stopped) {
                (true, _) => "The call is over.",
                (false, true) => "The call is over.",
                (false, false) => "The call is over. It never came to a breakpoint.",
            };
            self.say(Kind::Plain, text, cx);
            self.note = "The call is over.".into();
        }
        if end.is_undecided {
            self.set_phase(Phase::Undecided);
        }
        self.mark(cx);
    }

    fn decide(&mut self, keep: bool, cx: &mut Context<Self>) {
        let (command, note) = match keep {
            true => (Command::Keep, "What the call did is kept."),
            false => (Command::Undo, "What the call did is undone."),
        };
        self.send(command);
        self.note = note.into();
        self.say(Kind::Plain, note, cx);
        self.set_phase(Phase::Ending);
        cx.notify();
    }

    fn again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((launch, first)) = self.last.clone() {
            self.start(launch, first, false, window, cx);
        }
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
        }
    }

    // --- Drawing ---

    pub(super) fn status(&self) -> SharedString {
        let line = |stop: &Stop| stop.frames.first().map(|frame| frame.line);
        match self.phase() {
            None => self.note.clone(),
            Some(Phase::Starting) => "Starting…".into(),
            Some(Phase::Waiting) => "Waiting for a call…".into(),
            Some(Phase::Running) if self.stop.is_none() || self.is_stale => "Running…".into(),
            Some(Phase::Running | Phase::Stopped) => match self.stop.as_ref().and_then(line) {
                Some(line) => format!("Stopped at line {line}").into(),
                None => "Stopped".into(),
            },
            Some(Phase::Undecided) => "The call is over.".into(),
            Some(Phase::Ending) if self.note.is_empty() => "Stopping…".into(),
            Some(Phase::Ending) => self.note.clone(),
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let look = *cx.look();
        let is_ready = matches!(self.stage, Stage::Ready);
        let mut bar = ui::bar();
        if self.run.is_none() {
            bar = bar
                .child(
                    ui::primary_button("debug", "Debug…")
                        .icon(IconName::Bug)
                        .disabled(!is_ready)
                        .on_click(cx.listener(|this, _, window, cx| this.ask(window, cx))),
                )
                .when(self.last.is_some(), |bar| {
                    bar.child(
                        ui::ghost_button("again", "Again")
                            .icon(IconName::RotateCcw)
                            .tooltip("The same call once more")
                            .disabled(!is_ready)
                            .on_click(cx.listener(|this, _, window, cx| this.again(window, cx))),
                    )
                });
        } else {
            type Go = fn() -> Command;
            let steps: [(&'static str, &'static str, IconName, bool, Go); 4] = [
                (
                    "debugger.continue",
                    "Continue to the next breakpoint",
                    IconName::StepForward,
                    self.can_step(),
                    || Command::Continue,
                ),
                (
                    "debugger.over",
                    "Step over",
                    IconName::RedoDot,
                    self.can_step(),
                    || Command::StepOver,
                ),
                (
                    "debugger.into",
                    "Step into",
                    IconName::ArrowDownToDot,
                    self.can_step(),
                    || Command::StepInto,
                ),
                (
                    "debugger.out",
                    "Step out",
                    IconName::ArrowUpFromDot,
                    self.can_step_out(),
                    || Command::StepOut,
                ),
            ];
            for (id, label, icon, enabled, step) in steps {
                let hint = commands::with_shortcut(label, id, cx);
                let button = match id {
                    "debugger.continue" => ui::primary_button(id, "Continue").icon(IconName::Play),
                    _ => ui::icon_button(id, icon, label, cx),
                };
                bar = bar.child(
                    button
                        .disabled(!enabled)
                        .tooltip(hint)
                        .accessibility_label(label)
                        .on_click(cx.listener(move |this, _, _, cx| this.go(step(), cx))),
                );
            }
            bar = bar.child(
                ui::ghost_button("debugger.stop", "Stop")
                    .icon(IconName::Square)
                    .disabled(!self.is_active())
                    .tooltip(commands::with_shortcut("Stop", "debugger.stop", cx))
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            );
        }
        let is_busy = matches!(
            self.phase(),
            Some(Phase::Starting | Phase::Waiting | Phase::Ending)
        ) || self.is_stale;
        let name = self.sources.get(&self.shown);
        let is_elsewhere = self.shown != self.routine;
        bar.child(
            h_flex()
                .ml(size(8.))
                .gap(size(8.))
                .flex_shrink_0()
                .body()
                .when(is_busy, |this| this.child(Spinner::new().xsmall()))
                .child(match self.is_stopped() {
                    true => div()
                        .px(size(8.))
                        .py(size(2.))
                        .rounded(size(10.))
                        .bg(look.changed.opacity(0.35))
                        .small_text()
                        .title_font()
                        .font_weight(FontWeight::BOLD)
                        .child(self.status()),
                    false => div().text_color(look.quiet).child(self.status()),
                }),
        )
        .child(ui::gap())
        .when(is_elsewhere, |bar| {
            bar.child(
                ui::ghost_button("back", "Back to the first routine").on_click(cx.listener(
                    |this, _, window, cx| {
                        this.show_code(this.routine, None, false, window, cx);
                    },
                )),
            )
        })
        .children(name.map(|source| {
            div()
                .min_w_0()
                .truncate()
                .body()
                .text_color(cx.look().quiet)
                .child(source.name.clone())
        }))
        .when(self.has_source(), |bar| {
            bar.child(ui::menus::more_button(
                "debugger-more",
                |_, cx| {
                    let entries = ["debugger.breakpoint", "debugger.debug"];
                    let entries = entries.into_iter();
                    entries
                        .filter_map(|id| Entry::command(id, "", cx))
                        .collect()
                },
                cx,
            ))
        })
    }

    fn decision(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.phase() != Some(Phase::Undecided) {
            return None;
        }
        let bar = ui::note(
            NoteKind::Warning,
            "Keep what the call did to the database? Until then its locks stay.",
            cx,
        )
        .mx(size(12.))
        .mb(size(8.))
        .items_center()
        .child(
            ui::plain_button("keep", "Keep changes")
                .on_click(cx.listener(|this, _, _, cx| this.decide(true, cx))),
        )
        .child(
            ui::primary_button("undo", "Undo changes")
                .on_click(cx.listener(|this, _, _, cx| this.decide(false, cx))),
        );
        Some(bar.into_any_element())
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.stage {
            Stage::Offline => {
                return ui::empty(
                    Scene::Float,
                    "Not connected",
                    "This tab needs its connection.",
                )
                .child(
                    ui::primary_button("connect", "Connect")
                        .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                )
                .into_any_element();
            }
            Stage::Loading => {
                return v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new())
                    .into_any_element();
            }
            Stage::Failed(error) => {
                return ui::empty(Scene::Dive, "This can't be debugged", error.clone())
                    .into_any_element();
            }
            Stage::Setup(ready) => return self.setup(&ready.clone(), cx),
            Stage::Ready => {}
        }
        let code = div()
            .id("code")
            .size_full()
            .capture_any_mouse_down(cx.listener(Self::clicked))
            .child(
                Editor::new(&self.editor)
                    .readonly(true)
                    .h(relative(1.))
                    .bordered(false)
                    .aria_label("Code"),
            );
        v_resizable("debugger-panels")
            .child(
                resizable_panel().child(
                    h_resizable("debugger-top")
                        .child(resizable_panel().child(code))
                        .child(
                            resizable_panel()
                                .size(px(340.))
                                .size_range(px(220.)..px(1200.))
                                .child(self.side(cx)),
                        ),
                ),
            )
            .child(resizable_panel().size(px(190.)).child(self.output.clone()))
            .into_any_element()
    }
}

impl Focusable for DebuggerTab {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for DebuggerTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let error = self.error.as_ref();
        let error = error.map(|(text, _)| ui::banner(text.clone(), true, cx));
        v_flex()
            .size_full()
            .key_context(super::CONTEXT)
            .child(self.toolbar(cx))
            .children(error)
            .children(self.decision(cx))
            .child(div().flex_1().min_h_0().child(self.body(cx)))
    }
}
