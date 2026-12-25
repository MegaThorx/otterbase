use std::{ops::Range, path::PathBuf, sync::Arc, time::Duration};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Theme,
        input::{
            Editor, EditorState, Enter, GutterDecoration, GutterDecorationCollection, IndentInline,
            InputEvent, RangeDecoration, RangeDecorationCollection, RopeExt as _,
        },
        resizable::{resizable_panel, v_resizable},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Dialect, Session, TransactionState,
    catalog::{Introspect, Schemas},
    data::text_settings,
    dialect::{Isolation, Statement, risks, statement_at},
    driver,
    sql::{
        comment::toggle_comment,
        format::{FormatOptions, format},
        params::{Filled, fill, parameters},
    },
};
use serde_json::json;
use uuid::Uuid;

use super::{
    INDENT, KEYWORDS, MANUAL_COMMIT, PAGE_ROWS, RUN, completion,
    files::{self, FileLink},
    names,
    outcome::{Outcome, OutcomeEvent, Place, Prepared},
    parameters as ask,
    placeholders::Placeholders,
    prepare::{What, choose, is_password, prepare},
    problems::{self, Problems},
    toolbar::Clock,
};
use crate::{
    guard,
    registry::{Document, DocumentEvent, Saved},
    state::{
        State, catalogs::CatalogEvent, connections::ConnectionsEvent, notices,
        settings::SettingValues,
    },
    ui::{self, DraggedObject, Results},
};

/// How long typing has to pause before the statement at the cursor is looked
/// for again. Short enough to seem instant.
const LOOK_AFTER: Duration = Duration::from_millis(30);

/// The statement with a mark next to it, and the color of that.
#[derive(PartialEq)]
enum Marked {
    /// The text is another one now, so the marks have to be set again.
    Unknown,
    Is(Option<(Range<usize>, Hsla)>),
}

pub struct QueryEditor {
    number: u64,
    name: Option<String>,
    pub(super) file: Option<FileLink>,
    /// The text isn't what the file holds.
    pub(super) unsaved: bool,
    pub editor: Entity<EditorState>,
    pub outcome: Entity<Outcome>,
    /// The result on show, or the one that was last. It changes with each run,
    /// so don't hold on to it.
    pub results: Entity<Results>,
    pub(super) connection: Option<Uuid>,
    /// This tab's own session, so tabs never wait for each other and each has
    /// its own transaction. Opened when it is first needed.
    pub(super) session: Option<Session>,
    /// Gets a run ready: asks for parameters, opens the session, and so on.
    /// Dropping it stops that.
    pub(super) preparing: Option<Task<()>>,
    /// Whether the last run has statements that change something.
    changes: bool,
    /// Notices when the server hangs up.
    watch: Task<()>,
    pub(super) manual_commit: bool,
    pub(super) isolation: Isolation,
    /// As the server last told.
    pub(super) transaction: TransactionState,
    /// Commits or rolls back.
    pub(super) ending: Option<Task<()>>,
    /// How long the statement runs that runs now.
    pub(super) clock: Option<Clock>,
    values: ask::Values,
    pub(super) search_path: Arc<[String]>,
    /// False as long as the path is only what most servers use.
    pub(super) path_known: bool,
    /// The connection whose names were asked for last.
    names_of: Option<Uuid>,
    /// What follows after a completion was inserted.
    pub(super) follow: Vec<completion::Follow>,
    placeholders: Placeholders,
    /// Of the text as it was at the last look.
    pub(super) statements: Arc<Vec<Statement>>,
    pub(super) problems: Problems,
    pub(super) links: names::Links,
    /// The marks at all uses of the name at the cursor.
    pub(super) uses: RangeDecorationCollection,
    /// The cursor and the length of the text they were looked for with.
    pub(super) uses_at: (usize, usize),
    pub(super) marking: Task<()>,
    looking: Task<()>,
    mark: GutterDecorationCollection,
    frame: RangeDecorationCollection,
    /// Where they are, and their color.
    marked: Marked,
    /// The cursor and scroll position that were last saved.
    place: (usize, i64),
    pub(super) window: AnyWindowHandle,
    _subscriptions: Vec<Subscription>,
}

/// Numbers new tabs, starting after those that came back.
#[derive(Default)]
struct LastNumber(u64);

impl Global for LastNumber {}

impl EventEmitter<DocumentEvent> for QueryEditor {}

impl Document for QueryEditor {
    const KIND: &'static str = "query";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let last = cx.default_global::<LastNumber>();
        let number = saved.state["number"]
            .as_u64()
            .unwrap_or(last.0.saturating_add(1));
        last.0 = last.0.max(number);
        let state = &saved.state;
        let came_back = state["number"].is_u64();
        let restored = |name: &str| state[name].clone();
        let file: Option<FileLink> = serde_json::from_value(restored("file")).ok();
        let cursor = |name: &str| state[name].as_u64().unwrap_or(0) as usize;
        let selection = cursor("anchor")..cursor("cursor");
        let scroll = state["scroll"].as_i64().unwrap_or(0);

        let this = cx.weak_entity();
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .default_value(saved.text);
            completion::Provider::for_query(this.clone()).attach(&mut editor);
            names::install(&mut editor, this);
            let end = editor.text().len();
            let clip = |at: usize| editor.text().floor_char_boundary(at.min(end));
            let (from, to) = (clip(selection.start), clip(selection.end));
            if to > 0 || from > 0 {
                editor.set_selected_range(from.min(to)..from.max(to), cx);
            }
            if scroll < 0 {
                editor.set_scroll_y_f64(scroll as f64, cx);
            }
            editor
        });
        let (mark, frame, uses, ruler) = editor.update(cx, |editor, cx| {
            (
                editor.create_gutter_decorations_collection(Vec::new(), cx),
                editor.create_range_decorations_collection(Vec::new(), cx),
                editor.create_range_decorations_collection(Vec::new(), cx),
                editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            )
        });
        let hint = match came_back && end_of(&editor, cx) > 0 {
            true => "Results aren't kept when Otterbase quits. Run the query again to see them.",
            false => "Run a statement to see its result here.",
        };
        let outcome = cx.new(|_| Outcome::new(hint));
        let results = cx.new(|cx| Results::new("", window, cx));
        let connections = State::global(cx).connections.clone();
        let catalogs = State::global(cx).catalogs.clone();
        let subscriptions = vec![
            cx.subscribe_in(&editor, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.text_changed(cx);
                }
            }),
            cx.observe(&editor, |this, _, cx| this.moved(cx)),
            // The marks keep the color they were made with.
            cx.observe_global::<Theme>(|this, cx| {
                this.marked = Marked::Unknown;
                this.mark_statement(cx);
                this.draw_problems(cx);
            }),
            cx.observe_global::<SettingValues>(Self::check_again),
            cx.subscribe(&catalogs, |this, _, event, cx| {
                let CatalogEvent::Changed(id) = event;
                if this.next_connection(cx) == Some(*id) {
                    this.catalog_changed(cx);
                }
            }),
            cx.observe(&outcome, |this, _, cx| {
                this.follow_time(cx);
                cx.notify();
            }),
            cx.subscribe_in(&outcome, window, Self::on_outcome),
            cx.subscribe(&connections, |this, _, event, cx| match event {
                ConnectionsEvent::Closed { id, lost } => {
                    problems::forget_connection(*id, cx);
                    if this.connection == Some(*id) {
                        this.disconnect(*lost, cx);
                        this.check_again(cx);
                    }
                }
                ConnectionsEvent::Opened(id) if this.next_connection(cx) == Some(*id) => {
                    this.want_names(cx);
                    this.read_search_path(cx);
                    // To save rows that were changed before the connection was lost.
                    let has_changes = this.outcome.read(cx).is_unsaved(cx);
                    if has_changes && this.session.is_none() && this.preparing.is_none() {
                        this.connect(None, cx);
                    }
                }
                ConnectionsEvent::Changed => {
                    this.follow_active(cx);
                    cx.notify();
                }
                _ => {}
            }),
        ];
        let mut this = Self {
            number,
            name: serde_json::from_value(restored("name")).ok(),
            unsaved: false,
            file,
            editor,
            outcome,
            results,
            connection: saved.connection,
            session: None,
            preparing: None,
            changes: false,
            watch: Task::ready(()),
            manual_commit: state["manual_commit"]
                .as_bool()
                .unwrap_or_else(|| MANUAL_COMMIT.get(cx)),
            isolation: serde_json::from_value(restored("isolation")).unwrap_or_default(),
            transaction: TransactionState::None,
            ending: None,
            clock: None,
            values: serde_json::from_value(restored("values")).unwrap_or_default(),
            search_path: Arc::from(["pg_catalog".to_owned(), "public".to_owned()]),
            follow: Vec::new(),
            placeholders: Placeholders::default(),
            path_known: false,
            names_of: None,
            statements: Arc::default(),
            problems: Problems::new(ruler),
            links: names::Links::new(),
            uses,
            uses_at: (usize::MAX, 0),
            marking: Task::ready(()),
            looking: Task::ready(()),
            mark,
            frame,
            marked: Marked::Unknown,
            place: (selection.end, scroll),
            window: window.window_handle(),
            _subscriptions: subscriptions,
        };
        this.look(cx);
        this.names_of = this.next_connection(cx);
        this.want_names(cx);
        this.read_search_path(cx);
        this.check_again(cx);
        this
    }

    fn save(&self, cx: &App) -> Saved {
        let editor = self.editor.read(cx);
        let selection = editor.selected_range();
        let cursor = editor.cursor();
        let anchor = match cursor == selection.start {
            true => selection.end,
            false => selection.start,
        };
        let values = self.values.iter().filter(|(name, _)| !ask::is_secret(name));
        Saved {
            connection: self.connection,
            state: json!({
                "number": self.number,
                "name": self.name,
                "file": self.file,
                "manual_commit": self.manual_commit,
                "isolation": self.isolation,
                "values": values.collect::<std::collections::BTreeMap<_, _>>(),
                "cursor": cursor,
                "anchor": anchor,
                "scroll": editor.scroll_y_f64() as i64,
            }),
            text: editor.value().to_string(),
        }
    }

    /// Without a number it gets its own.
    fn copy(&self, cx: &App) -> Saved {
        let mut saved = self.save(cx);
        if let Some(state) = saved.state.as_object_mut() {
            state.remove("number");
        }
        saved
    }

    fn title(&self, _: &App) -> SharedString {
        let mark = if self.unsaved { "• " } else { "" };
        format!("{mark}{}", self.plain_title()).into()
    }

    fn icon(&self) -> IconName {
        IconName::SquareCode
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }

    fn closing(&self, cx: &App) -> Option<SharedString> {
        let title = self.plain_title();
        let rows = self.outcome.read(cx).is_unsaved(cx);
        let open = self.transaction != TransactionState::None;
        let mut lost = Vec::new();
        match (rows, open) {
            (true, true) => lost.push(format!(
                "“{title}” has changed rows that aren't saved, and an open transaction. The \
                 changes of both are lost."
            )),
            (true, false) => {
                lost.push(format!("“{title}” has changed rows that aren't saved."));
            }
            (false, true) => lost.push(format!(
                "“{title}” has an open transaction. Its changes are rolled back."
            )),
            (false, false) => {}
        }
        if let Some(file) = self.file.as_ref().filter(|_| self.unsaved) {
            let path = file.path.display();
            lost.push(format!("Changes to “{title}” aren't saved to {path}."));
        }
        (!lost.is_empty()).then(|| lost.join(" ").into())
    }

    fn is_kept(&self, cx: &App) -> bool {
        self.transaction == TransactionState::None && !self.outcome.read(cx).is_unsaved(cx)
    }

    fn interrupted(&self, cx: &App) -> Option<SharedString> {
        let title = self.plain_title();
        (self.changes && self.outcome.read(cx).is_busy()).then(|| {
            format!(
                "“{title}” is still running a statement that changes something. It will be stopped."
            )
            .into()
        })
    }
}

fn end_of(editor: &Entity<EditorState>, cx: &App) -> usize {
    editor.read(cx).text().len()
}

impl QueryEditor {
    pub fn plain_title(&self) -> String {
        let file = self.file.as_ref().and_then(|file| file.path.file_name());
        match (&self.name, file) {
            (Some(name), _) => name.clone(),
            (None, Some(file)) => file.to_string_lossy().into_owned(),
            (None, None) => format!("Query {}", self.number),
        }
    }

    pub fn is_running(&self, cx: &App) -> bool {
        self.preparing.is_some() || self.outcome.read(cx).is_running()
    }

    /// Whether the server or the app is working for this tab. A result that
    /// waits for somebody to scroll down doesn't count.
    pub fn is_busy(&self, cx: &App) -> bool {
        let outcome = self.outcome.read(cx);
        self.preparing.is_some()
            || self.ending.is_some()
            || outcome.is_busy()
            || outcome.is_saving(cx)
    }

    /// Whether the tab has its session.
    pub fn is_connected(&self) -> bool {
        self.session.is_some()
    }

    pub fn dialect(&self, cx: &App) -> &'static dyn Dialect {
        let connections = State::global(cx).connections.read(cx);
        let known = self.connection.and_then(|id| connections.dialect(id));
        match (&self.session, known) {
            (Some(session), _) => session.driver().dialect(),
            (None, Some(dialect)) => dialect,
            // Splitting and formatting work without a connection.
            (None, None) => {
                let driver = driver::by_id("postgres").expect("it is always there");
                driver.dialect()
            }
        }
    }

    /// The connection and the schemas whose names completion offers.
    pub(super) fn completion_scope(&self, cx: &App) -> (Option<Uuid>, Arc<[String]>) {
        (self.next_connection(cx), self.search_path.clone())
    }

    /// Where the text would run. A tab without a connection takes the active
    /// one, but not if its own is gone.
    pub(super) fn next_connection(&self, cx: &App) -> Option<Uuid> {
        let connections = &State::global(cx).connections;
        self.connection.or_else(|| connections.read(cx).active())
    }

    /// A tab without a connection goes by the names of the active one, which
    /// may be another one now.
    fn follow_active(&mut self, cx: &mut Context<Self>) {
        let next = self.next_connection(cx);
        if next != self.names_of {
            self.names_of = next;
            self.path_known = false;
            self.want_names(cx);
            self.read_search_path(cx);
            self.check_again(cx);
        }
    }

    /// Something that is saved with the tab is different now.
    fn changed(&self, cx: &mut Context<Self>) {
        cx.emit(DocumentEvent::Changed);
        cx.notify();
    }

    // --- The text ---

    fn text_changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(DocumentEvent::Changed);
        self.look(cx);
        self.text_moved(cx);
        let follow = std::mem::take(&mut self.follow);
        let editor = self.editor.read(cx);
        let (text, cursor) = (editor.text(), editor.cursor());
        let inserted = follow.into_iter().find_map(|follow| {
            let start = cursor.checked_sub(follow.text.len())?;
            let same = text.is_char_boundary(start)
                && text.slice(start..cursor).chars().eq(follow.text.chars());
            same.then_some((start, follow))
        });
        if let Some((start, follow)) = inserted {
            // The menu still has the editor in use.
            let this = cx.entity();
            cx.defer(move |cx| {
                this.update(cx, |this, cx| {
                    let editor = this.editor.clone();
                    this.placeholders.begin(start, follow.stops, &editor, cx);
                });
            });
        }
    }

    /// The cursor may be somewhere else.
    fn moved(&mut self, cx: &mut Context<Self>) {
        self.mark_statement(cx);
        self.mark_uses_soon(cx);
        let editor = self.editor.read(cx);
        let place = (editor.cursor(), editor.scroll_y_f64() as i64);
        let length = editor.text().len();
        self.placeholders.moved(place.0, length, cx);
        if place != self.place {
            self.place = place;
            cx.emit(DocumentEvent::Changed);
        }
    }

    /// Finds the statements of the text, and whether the file is up to date.
    fn look(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().clone();
        let (dialect, saved) = (self.dialect(cx), self.file.as_ref().map(|file| file.hash));
        self.looking = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOOK_AFTER).await;
            let looked = cx.background_spawn(async move {
                let text = text.to_string();
                let unsaved = saved.is_some_and(|hash| hash != files::hash(&text));
                (dialect.split(&text), unsaved)
            });
            let (statements, unsaved) = looked.await;
            let _ = this.update(cx, |this, cx| {
                this.statements = Arc::new(statements);
                this.marked = Marked::Unknown;
                this.mark_statement(cx);
                if this.unsaved != unsaved {
                    this.unsaved = unsaved;
                    this.changed(cx);
                }
            });
        });
    }

    /// Shows which statement would run by a line next to it, and by a frame if
    /// it shares its lines with others.
    fn mark_statement(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let wanted = match editor.selected_range() {
            selection if !selection.is_empty() => Some(selection),
            _ if RUN.get(cx) != What::Statement => None,
            _ => statement_at(&self.statements, editor.cursor()).map(|found| found.range.clone()),
        };
        let end = editor.text().len();
        let wanted = wanted
            .map(|range| range.start.min(end)..range.end.min(end))
            .map(|range| (range, cx.theme().blue));
        let wanted = Marked::Is(wanted);
        if wanted == self.marked {
            return;
        }
        let row = |offset: usize| editor.text().offset_to_point(offset.min(end)).row;
        // Only its neighbors can stand on the same line.
        let shares_line = |range: &Range<usize>| {
            let ix = self
                .statements
                .partition_point(|other| other.range.start < range.start);
            let before = ix.checked_sub(1).and_then(|ix| self.statements.get(ix));
            let after = self.statements.get(ix + 1);
            before.is_some_and(|other| row(other.range.end) == row(range.start))
                || after.is_some_and(|other| row(other.range.start) == row(range.end))
        };
        let selected = !editor.selected_range().is_empty();
        let Marked::Is(range) = &wanted else {
            return;
        };
        let frame = range
            .iter()
            .filter(|(range, _)| !selected && shares_line(range))
            .map(|(range, color)| {
                RangeDecoration::new(range.clone()).with_color(color.opacity(0.5))
            });
        let frame = frame.collect();
        let mark = range.iter().map(|(range, color)| {
            // Whole lines, as the mark is missing if the range starts in
            // the wrapped part of one.
            let from = editor.text().line_start_offset(row(range.start));
            let to = editor.text().line_end_offset(row(range.end));
            GutterDecoration::new(from..to).with_color(*color)
        });
        let mark = mark.collect();
        self.mark.set(mark, cx);
        self.frame.set(frame, cx);
        self.marked = wanted;
    }

    /// Replaces a part of the text so that it can be undone.
    fn replace(
        &mut self,
        range: Range<usize>,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            editor.replace(text, window, cx);
        });
    }

    /// Formats the selection, or everything.
    pub fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = FormatOptions {
            keywords: KEYWORDS.get(cx),
            indent: INDENT.get(cx) as usize,
            ..FormatOptions::default()
        };
        let editor = self.editor.read(cx);
        let (rope, selection) = (editor.text().clone(), editor.selected_range());
        let (cursor, dialect) = (editor.cursor(), self.dialect(cx));
        let whole = selection.is_empty();
        cx.spawn_in(window, async move |this, cx| {
            let before = rope.clone();
            let formatted = cx.background_spawn(async move {
                let text = rope.to_string();
                let range = if whole { 0..text.len() } else { selection };
                let new = format(&text[range.clone()], dialect, &options)?;
                // The cursor stays behind the same character.
                let is_text = |c: &char| !c.is_whitespace();
                let behind = text[range.start..cursor.max(range.start)]
                    .chars()
                    .filter(is_text)
                    .count();
                let after = new.char_indices().filter(|(_, c)| is_text(c));
                let place = match behind {
                    0 => 0,
                    _ => after
                        .skip(behind - 1)
                        .map(|(at, c)| at + c.len_utf8())
                        .next()
                        .unwrap_or(new.len()),
                };
                Some((range, new, place))
            });
            let formatted = formatted.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some((range, new, place)) = formatted else {
                    let text = "Close all quotes, comments, and dollar quotes first.";
                    return notices::info("This can't be formatted", text, cx);
                };
                // Typed on meanwhile.
                if *this.editor.read(cx).text() != before {
                    return;
                }
                let (start, length) = (range.start, new.len());
                if rope_piece(&before, &range) == new {
                    return;
                }
                this.replace(range, new, window, cx);
                this.editor.update(cx, |editor, cx| {
                    let selection = match whole {
                        true => start + place..start + place,
                        false => start..start + length,
                    };
                    editor.set_selected_range(selection, cx);
                });
            });
        })
        .detach();
    }

    /// Turns the selected lines into comments, or back.
    pub fn toggle_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let text = editor.text();
        let selection = editor.selected_range();
        let cursor = editor.cursor();
        // Only the lines around the selection matter, however long the text.
        let from = text.line_start_offset(text.offset_to_point(selection.start).row);
        let to = text.line_end_offset(text.offset_to_point(selection.end).row);
        let piece = rope_piece(text, &(from..to));
        let local = selection.start - from..selection.end - from;
        let Some(edit) = toggle_comment(&piece, local) else {
            return;
        };
        let range = from + edit.range.start..from + edit.range.end;
        let (old, new) = (range.len(), edit.text.len());
        let start = range.start;
        self.replace(range, edit.text, window, cx);
        self.editor.update(cx, |editor, cx| {
            let selection = match selection.is_empty() {
                // The cursor keeps its distance to the end of the line.
                true => {
                    let at = (cursor + new).saturating_sub(old).max(start);
                    let at = editor.text().floor_char_boundary(at);
                    at..at
                }
                false => start..start + new,
            };
            editor.set_selected_range(selection, cx);
        });
    }

    /// Inserts a snippet at the cursor and goes to its first placeholder.
    pub fn insert_snippet(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (text, stops) = super::placeholders::expand(sql);
        let start = self.editor.read(cx).selected_range().start;
        self.editor.update(cx, |editor, cx| {
            editor.replace(text, window, cx);
            editor.focus(window, cx);
        });
        if !stops.is_empty() {
            let editor = self.editor.clone();
            self.placeholders.begin(start, stops, &editor, cx);
        }
    }

    /// Puts text in place of the selection.
    pub fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.replace(text.to_owned(), window, cx);
            editor.focus(window, cx);
        });
    }

    /// The selected text, or everything.
    pub fn selection_or_all(&self, cx: &App) -> String {
        let editor = self.editor.read(cx);
        match editor.selected_range().is_empty() {
            true => editor.value().to_string(),
            false => editor.selected_text().to_string(),
        }
    }

    pub(super) fn complete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.show_completions(window, cx));
    }

    pub(super) fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let rename = move |name: String, _: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| this.set_name(name, cx));
        };
        ui::ask_text(
            "Rename tab",
            &self.plain_title(),
            "Rename",
            rename,
            window,
            cx,
        );
    }

    pub fn set_name(&mut self, name: String, cx: &mut Context<Self>) {
        self.name = Some(name);
        self.changed(cx);
    }

    // --- Files ---

    /// Saves to the file of this tab, or asks for one.
    pub(super) fn save_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.file.clone() else {
            return self.save_file_as(window, cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let path = link.path.clone();
            let changed = cx.background_spawn(async move { files::changed_meanwhile(&link) });
            let changed = changed.await;
            let _ = this.update_in(cx, |this, window, cx| match changed {
                true => this.confirm_overwrite(path, window, cx),
                false => this.write_file(path, cx),
            });
        })
        .detach();
    }

    fn confirm_overwrite(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::{WindowExt as _, button::ButtonVariant};
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, path) = (this.clone(), path.clone());
            alert
                .title("Replace the file?")
                .description(format!(
                    "{} was changed by another program since you opened it.",
                    path.display()
                ))
                .ok_text("Replace")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.write_file(path.clone(), cx));
                    true
                })
        });
    }

    pub(super) fn save_file_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.file.as_ref().map(|file| file.path.clone());
        let directory = old
            .as_ref()
            .and_then(|path| Some(path.parent()?.to_owned()))
            .or_else(std::env::home_dir)
            .unwrap_or_default();
        let title = self.plain_title();
        let name = match title.ends_with(".sql") {
            true => title,
            false => format!("{title}.sql"),
        };
        let chosen = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let _ = this.update(cx, |this, cx| match chosen {
                Ok(Ok(Some(path))) => this.write_file(path, cx),
                Ok(Err(error)) => {
                    notices::error("The file dialog can't be shown", error.to_string(), cx);
                }
                _ => {}
            });
        })
        .detach();
    }

    pub fn write_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().clone();
        cx.spawn(async move |this, cx| {
            let written =
                cx.background_spawn(async move { files::write(&path, &text.to_string()) });
            let written = written.await;
            let _ = this.update(cx, |this, cx| match written {
                Ok(link) => {
                    this.file = Some(link);
                    this.changed(cx);
                    this.look(cx);
                }
                Err(error) => notices::error("The file wasn't saved", error, cx),
            });
        })
        .detach();
    }

    // --- The connection ---

    pub(super) fn set_connection(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.connection != Some(id) {
            self.disconnect(false, cx);
            self.connection = Some(id);
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| connections.set_active(id, cx));
            self.changed(cx);
            self.follow_active(cx);
        }
    }

    /// Gives up the session. If it was `lost`, a running query says so itself.
    fn disconnect(&mut self, lost: bool, cx: &mut Context<Self>) {
        let was_open = self.transaction != TransactionState::None;
        self.preparing = None;
        self.ending = None;
        self.watch = Task::ready(());
        self.outcome
            .update(cx, |outcome, cx| outcome.disconnect(lost, cx));
        self.session = None;
        self.session_is_new(cx);
        self.transaction = TransactionState::None;
        if was_open {
            self.fail(
                "The connection was closed. The open transaction was rolled back.",
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn fail(&mut self, message: &str, cx: &mut Context<Self>) {
        self.outcome
            .update(cx, |outcome, cx| outcome.fail(message, cx));
    }

    /// Opens the session of this tab, then runs `sql`.
    pub fn connect(&mut self, sql: Option<String>, cx: &mut Context<Self>) {
        match sql {
            Some(sql) => self.run_sql(sql, cx),
            None => {
                let this = cx.weak_entity();
                self.preparing = Some(cx.spawn(async move |_, cx| {
                    let _ = Self::session(&this, cx).await;
                    let _ = this.update(cx, |this, cx| {
                        this.preparing = None;
                        cx.notify();
                    });
                }));
            }
        }
        cx.notify();
    }

    /// The session of this tab, opened if it has none. Says itself what goes
    /// wrong.
    pub(super) async fn session(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Option<Session> {
        let opened = this.update(cx, |this, cx| {
            match &this.session {
                Some(session) if session.is_closed() => {
                    // Going on by itself could run half of a transaction.
                    this.session = None;
                    let message = "The server closed the connection. Run again to connect again.";
                    this.fail(message, cx);
                    return Err(None);
                }
                Some(session) => return Err(Some(session.clone())),
                None => {}
            }
            let connections = State::global(cx).connections.clone();
            // A tab without a connection takes the active one. A tab whose own
            // is gone doesn't: its SQL could end up on the wrong server.
            let Some(id) = this.connection.or_else(|| connections.read(cx).active()) else {
                this.fail("Connect to a database first.", cx);
                return Err(None);
            };
            if connections.read(cx).profile(id).is_none() {
                let message = "The connection of this tab is gone. Choose another one above.";
                this.fail(message, cx);
                return Err(None);
            }
            if this.connection.is_none() {
                this.connection = Some(id);
                this.changed(cx);
            }
            Ok(connections.update(cx, |connections, cx| connections.open(id, cx)))
        });
        let opened = match opened.ok()? {
            Ok(opened) => opened,
            Err(session) => return session,
        };
        let session = match opened.recv().await {
            Ok(Ok(connection)) => match connection.open_session().recv().await {
                Ok(Ok(session)) => {
                    let settings = text_settings(&session).await.ok();
                    Ok(Ok((connection, session, settings)))
                }
                Ok(Err(error)) => Ok(Err(error)),
                Err(error) => Err(error),
            },
            Ok(Err(error)) => Ok(Err(error)),
            Err(error) => Err(error),
        };
        let session = this.update(cx, |this, cx| match session {
            Ok(Ok((connection, session, settings))) => {
                this.outcome.update(cx, |outcome, _| {
                    outcome.connected(&connection, session.clone(), settings);
                });
                this.connected(session.clone(), cx);
                Some(session)
            }
            Ok(Err(error)) => {
                this.fail(&error.message, cx);
                None
            }
            Err(_) => {
                this.fail("Connecting was stopped.", cx);
                None
            }
        });
        session.ok()?
    }

    fn connected(&mut self, session: Session, cx: &mut Context<Self>) {
        self.session = Some(session.clone());
        self.transaction = TransactionState::None;
        self.session_is_new(cx);
        self.read_search_path(cx);
        self.watch = cx.spawn(async move |this, cx| {
            session.closed().await;
            let _ = this.update(cx, |this, cx| {
                let was_open = this.transaction != TransactionState::None;
                this.transaction = TransactionState::None;
                if was_open {
                    let message =
                        "The server closed the connection. The open transaction was rolled back.";
                    this.fail(message, cx);
                }
                cx.notify();
            });
        });
        self.want_names(cx);
        cx.notify();
    }

    /// Reads the names completion offers, unless they are known. There has to be
    /// an open connection, but not a session yet: names are needed most while
    /// the first query is written.
    fn want_names(&self, cx: &mut Context<Self>) {
        if let Some(id) = self.next_connection(cx) {
            let dialect = State::global(cx).connections.read(cx).dialect(id);
            let built_in = dialect.and_then(|dialect| dialect.vocabulary().built_in);
            let catalogs = State::global(cx).catalogs.clone();
            catalogs.update(cx, |catalogs, cx| {
                let unread = catalogs.catalog(id).is_some_and(|catalog| {
                    let mut schemas = catalog.schemas.iter();
                    catalog.schemas.is_empty() || schemas.any(|s| !s.system && !s.loaded)
                });
                if unread {
                    let what = Introspect {
                        schemas: Schemas::User,
                        ..Introspect::default()
                    };
                    catalogs.read(id, what, cx);
                }
                if let Some(schema) = built_in {
                    catalogs.want_schema(id, schema, cx);
                }
            });
        }
    }

    /// Asks where names without a schema are looked for: the session of this
    /// tab, or before there is one, any other what a new one would do.
    fn read_search_path(&mut self, cx: &mut Context<Self>) {
        let own = self.session.clone();
        let connections = State::global(cx).connections.read(cx);
        let open = self.next_connection(cx);
        let open = open.and_then(|id| connections.connection(id));
        let asked = match (own.as_ref(), open) {
            (Some(own), _) => Some((own.clone(), own.driver().dialect().search_path_query())),
            (None, Some(open)) => {
                let sql = open.dialect().default_search_path_query();
                Some((open.metadata().clone(), sql))
            }
            (None, None) => None,
        };
        let Some((session, Some(sql))) = asked else {
            return;
        };
        cx.spawn(async move |this, cx| {
            // Not worth a message: completion then goes by what it knew.
            let Ok(rows) = session.fetch(sql).await else {
                return;
            };
            let path: Arc<[String]> = rows.iter().map(|row| row.text(0).to_owned()).collect();
            let _ = this.update(cx, |this, cx| {
                // Meanwhile the tab may have got a session of its own.
                if this.session.is_some() != own.is_some() {
                    return;
                }
                if !this.path_known || this.search_path != path {
                    this.search_path = path;
                    this.path_known = true;
                    this.check_again(cx);
                }
            });
        })
        .detach();
    }

    // --- Running ---

    /// Runs what the user set up for this: the selection, the statement at the
    /// cursor, or everything.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        self.run_part(RUN.get(cx), cx);
    }

    pub fn run_part(&mut self, what: What, cx: &mut Context<Self>) {
        let find = self.find_part(what, cx);
        self.start_run(find, cx);
    }

    /// The text of a part, and where it starts.
    pub(super) fn find_part(
        &self,
        what: What,
        cx: &mut Context<Self>,
    ) -> Task<Option<(String, Option<usize>)>> {
        let editor = self.editor.read(cx);
        let (text, selection) = (editor.text().clone(), editor.selected_range());
        let (cursor, dialect) = (editor.cursor(), self.dialect(cx));
        cx.background_spawn(async move {
            let text = text.to_string();
            let range = choose(&text, selection, cursor, what, dialect)?;
            Some((text[range.clone()].to_owned(), Some(range.start)))
        })
    }

    /// Runs SQL that isn't in the editor, for example from the history.
    pub fn run_sql(&mut self, sql: String, cx: &mut Context<Self>) {
        self.start_run(Task::ready(Some((sql, None))), cx);
    }

    /// Every run comes through here. `find` gives the text, and where it
    /// stands in the editor.
    fn start_run(&mut self, find: Task<Option<(String, Option<usize>)>>, cx: &mut Context<Self>) {
        if self.is_busy(cx) {
            let text = "Wait for it, cancel it, or use another tab.";
            return notices::info("A query is still running", text, cx);
        }
        self.clear_error(cx);
        self.editor
            .update(cx, |editor, cx| editor.dismiss_completion_overlay(cx));
        let this = cx.weak_entity();
        self.preparing = Some(cx.spawn(async move |_, cx| {
            let _ = Self::run_steps(&this, find, cx).await;
            let _ = this.update(cx, |this, cx| {
                this.preparing = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Works out what to send: asks for the values of parameters and fills them
    /// in. `None` if there is nothing to run, or the user changed their mind.
    pub(super) async fn read_part(
        this: &WeakEntity<Self>,
        find: Task<Option<(String, Option<usize>)>>,
        cx: &mut AsyncApp,
    ) -> Option<Prepared> {
        let (sql, start) = find.await?;
        let window = this.read_with(cx, |this, _| this.window).ok()?;
        let dialect = this.read_with(cx, |this, cx| this.dialect(cx)).ok()?;

        let text = sql.clone();
        let wanted = cx.background_spawn(async move { parameters(&text, dialect) });
        let wanted = wanted.await;
        let mut values = Vec::new();
        if !wanted.is_empty() {
            let last = this.read_with(cx, |this, _| this.values.clone()).ok()?;
            let asked = window.update(cx, |_, window, cx| {
                ask::ask(wanted, &last, dialect, window, cx)
            });
            values = asked.ok()?.recv().await.ok()?;
        }

        let prepared = cx.background_spawn(async move {
            let filled = match values.is_empty() {
                true => Filled::plain(sql.clone()),
                // Checked by the dialog already.
                false => fill(&sql, &values, dialect).ok()?,
            };
            values.retain(|(_, value)| !is_password(value, &filled.sql, dialect));
            let source = start.map(|start| (sql.into(), start));
            Some((prepare(filled, source, dialect), values))
        });
        let (prepared, values) = prepared.await?;
        if !values.is_empty() {
            let _ = this.update(cx, |this, cx| {
                let values = values
                    .into_iter()
                    .map(|(parameter, value)| (parameter.name, value));
                this.values.extend(values);
                this.changed(cx);
            });
        }
        Some(prepared)
    }

    /// `None` if there is nothing to run, or the user changed their mind.
    async fn run_steps(
        this: &WeakEntity<Self>,
        find: Task<Option<(String, Option<usize>)>>,
        cx: &mut AsyncApp,
    ) -> Option<()> {
        let prepared = Self::read_part(this, find, cx).await?;
        let window = this.read_with(cx, |this, _| this.window).ok()?;

        // Settled before the question, so that the answer counts for the
        // connection that was asked about.
        let connection = this.update(cx, |this, cx| {
            let connections = State::global(cx).connections.read(cx);
            this.connection.or_else(|| connections.active())
        });
        let connection = connection.ok()?;
        let allowed = window.update(cx, |_, window, cx| {
            may_run(&prepared.filled.sql, connection, window, cx)
        });
        if !allowed.ok()?.await {
            return None;
        }
        let is_same = this.update(cx, |this, cx| {
            if this.connection.is_none() && connection.is_some() {
                this.connection = connection;
                this.changed(cx);
            }
            this.connection == connection
        });
        if !is_same.ok()? {
            return None;
        }

        let dialect = this.read_with(cx, |this, cx| this.dialect(cx)).ok()?;
        let sql = prepared.filled.sql.clone();
        let changes = cx.background_spawn(async move { !risks(dialect, &sql).is_empty() });
        let changes = changes.await;
        let session = Self::session(this, cx).await?;
        Self::settle(this, cx).await?;
        let started = window.update(cx, |_, window, cx| {
            this.update(cx, |this, cx| {
                this.session_runs(&prepared.filled.sql, cx);
                this.changes = changes;
                let page = PAGE_ROWS.get(cx) as usize;
                let begin = this.begin(cx);
                this.outcome.update(cx, |outcome, cx| {
                    outcome.start(&session, prepared, page, begin, window, cx);
                });
                // In the same step, so that it never seems to be idle.
                this.preparing = None;
                cx.notify();
            })
        });
        started.ok()?.ok()
    }

    /// Frees the session of what earlier runs still do with it.
    pub(super) async fn settle(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Option<()> {
        let settled = this.update(cx, |this, cx| {
            this.outcome.update(cx, |outcome, cx| outcome.settle(cx))
        });
        for settled in settled.ok()? {
            let _ = settled.recv().await;
        }
        Some(())
    }

    /// What starts a transaction, if the user commits by hand.
    pub(super) fn begin(&self, cx: &App) -> Option<String> {
        self.manual_commit
            .then(|| self.dialect(cx).begin(self.isolation))
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.preparing.take().is_some() {
            self.fail("Cancelled.", cx);
        }
        self.outcome.update(cx, |outcome, cx| outcome.cancel(cx));
        cx.notify();
    }

    /// Puts the name of a dropped object where the pointer is.
    fn take_name(&mut self, dragged: &DraggedObject, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            let (offset, _) = editor.index_for_mouse_position(window.mouse_position());
            let position = editor.text().offset_to_position(offset);
            editor.set_cursor_position(position, window, cx);
            editor.insert(dragged.text.clone(), window, cx);
        });
    }

    fn on_outcome(
        &mut self,
        _: &Entity<Outcome>,
        event: &OutcomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            OutcomeEvent::Progress => self.update_transaction(cx),
            OutcomeEvent::Shown(results) => self.results = results.clone(),
            OutcomeEvent::Failed(place, message) => {
                if let Some(place) = place {
                    self.show_error(place, message.clone(), cx);
                }
            }
            OutcomeEvent::PathChanged => {
                self.path_known = false;
                self.read_search_path(cx);
            }
            OutcomeEvent::Jump(place) => {
                let Some(offset) = self.find_place(place, cx) else {
                    let text = "It was changed or removed since.";
                    return notices::info("This text isn't in the editor any more", text, cx);
                };
                self.editor.update(cx, |editor, cx| {
                    let position = editor.text().offset_to_position(offset);
                    editor.set_cursor_position(position, window, cx);
                });
            }
        }
        cx.notify();
    }

    /// Where a place is now. The text before it may have changed, but not the
    /// text it is in.
    fn find_place(&self, place: &Place, cx: &App) -> Option<usize> {
        let text = self.editor.read(cx).text();
        let is_there = |start: usize| {
            let end = start + place.sql.len();
            end <= text.len()
                && text.is_char_boundary(start)
                && text.is_char_boundary(end)
                && text.slice(start..end).chars().eq(place.sql.chars())
        };
        let start = match is_there(place.base) {
            true => place.base,
            false => text.to_string().find(place.sql.as_ref())?,
        };
        Some(start + place.offset - place.base)
    }

    fn show_error(&mut self, place: &Place, message: SharedString, cx: &mut Context<Self>) {
        let Some(offset) = self.find_place(place, cx) else {
            return;
        };
        let text = self.editor.read(cx).text().clone();
        let word = text.slice(offset..text.len()).chars();
        let length: usize = word
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .map(char::len_utf8)
            .sum();
        // At the very end there is nothing to underline but what is before.
        let start = match length == 0 && offset == text.len() {
            true => text.floor_char_boundary(offset.saturating_sub(1)),
            false => offset,
        };
        let end = text.ceil_char_boundary((offset + length.max(1)).min(text.len()));
        self.set_run_error(start..end, message, cx);
    }

    pub(super) fn clear_error(&mut self, cx: &mut Context<Self>) {
        self.clear_run_error(cx);
    }
}

fn rope_piece(text: &gpui_kit::component::input::Rope, range: &Range<usize>) -> String {
    text.slice(range.clone()).to_string()
}

/// The one place that decides whether a run may start, after its parameters
/// are filled in and before anything is sent.
fn may_run(sql: &str, connection: Option<Uuid>, _: &mut Window, cx: &mut App) -> Task<bool> {
    match connection {
        Some(connection) => guard::allows(connection, sql, cx),
        // There is nothing to run it on, which is said when connecting.
        None => Task::ready(true),
    }
}

impl Focusable for QueryEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for QueryEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let editor = div()
            .size_full()
            .on_drop(cx.listener(Self::take_name))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                let editor = this.editor.clone();
                if !this.placeholders.is_empty() && this.placeholders.next(&editor, cx) {
                    cx.stop_propagation();
                } else if editor.read(cx).completion_menu_state().open {
                    // Many are used to Tab, and nobody wants to indent then.
                    cx.stop_propagation();
                    let enter = Enter {
                        secondary: false,
                        shift: false,
                    };
                    window.dispatch_action(Box::new(enter), cx);
                }
            }))
            .capture_action(
                cx.listener(|this, _: &gpui_kit::component::input::Escape, _, cx| {
                    this.placeholders.clear(cx);
                }),
            )
            .on_action(cx.listener(|this, fix: &names::ApplyFix, window, cx| {
                this.apply_fix(fix, window, cx);
            }))
            .child(
                Editor::new(&self.editor)
                    .h(relative(1.))
                    .bordered(false)
                    .context_menu(move |menu, _, cx| names::context_menu(&this, menu, cx)),
            );
        v_flex()
            .size_full()
            .key_context(super::CONTEXT)
            .child(self.toolbar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("panels")
                        .child(resizable_panel().size(px(280.)).child(editor))
                        .child(resizable_panel().child(self.outcome.clone())),
                ),
            )
    }
}
