//! What the editor offers for the name at the cursor: fixes and changes, its
//! definition and description, all its uses, and another name.

use std::{collections::VecDeque, ops::Range, rc::Rc, str::FromStr as _, time::Duration};

use anyhow::Result;
use gpui_kit::{
    base::input::{InputHitArea, ToggleCodeActions},
    component::{
        ActiveTheme as _,
        input::{
            CodeActionProvider, DefinitionProvider, EditorState, HoverProvider, RangeDecoration,
            RangeDecorationStyle, Rope, RopeExt as _,
        },
        native_menu::NativeMenu,
    },
    *,
};
use lsp_types::{CodeAction, Hover, HoverContents, LocationLink, MarkupContent, MarkupKind, Uri};
use otterbase_core::{
    catalog::{Catalog, ObjectKind, ObjectRef},
    rename::{Place, places},
    sql::navigate::{Description, Script, Symbol, Target},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    QueryEditor,
    problems::{Facts, apply_edits, fixes_at, markdown},
};
use crate::{
    features::{
        object::{self, Page},
        rename,
    },
    registry::RunCommand,
    state::notices,
    ui,
};

/// How long the cursor has to rest until the uses of a name stand out.
const HIGHLIGHT_AFTER: Duration = Duration::from_millis(150);
/// More places than anybody looks at.
const MAX_MARKED: usize = 500;
/// For links that lead to an object of the database.
const SCHEME: &str = "otterbase-object";

/// One entry of the menu for a place. Its texts belong together, so the text
/// it was made for must not have changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Change {
    edits: Vec<(Range<usize>, String)>,
    cursor: Option<usize>,
    length: usize,
}

/// Applies the fix with this title, which a menu offers with the mouse.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = otterbase, no_json)]
pub(super) struct ApplyFix {
    title: SharedString,
    at: usize,
}

pub(super) struct Provider {
    editor: WeakEntity<QueryEditor>,
}

/// Lets the editor offer what is in here.
pub(super) fn install(editor: &mut EditorState, this: WeakEntity<QueryEditor>) {
    let provider = Rc::new(Provider {
        editor: this.clone(),
    });
    let lsp = editor.lsp_mut();
    lsp.code_action_providers.push(provider.clone());
    lsp.hover_provider = Some(provider.clone());
    lsp.definition_provider = Some(provider);
    lsp.show_document = Some(Rc::new(move |shown, window, cx| {
        let Some(id) = object_link(&shown.uri) else {
            return false;
        };
        let this = this.clone();
        // The editor is in use right now.
        window.defer(cx, move |window, cx| {
            let target = this.read_with(cx, |this, _| {
                let mut links = this.links.iter();
                links.find(|link| link.0 == id).cloned()
            });
            if let Ok(Some((_, connection, object))) = target {
                object::open(connection, object, Page::Overview, window, cx);
            }
        });
        true
    }));
}

fn object_link(uri: &Uri) -> Option<u64> {
    uri.as_str()
        .strip_prefix(SCHEME)?
        .strip_prefix(':')?
        .parse()
        .ok()
}

/// The objects that links lead to: a number, the connection, and the object.
pub(super) type Links = VecDeque<(u64, Uuid, ObjectRef)>;

impl Provider {
    /// Reads the tab later, since it may be in use right now, and works on
    /// another thread.
    fn work<T: Send + 'static>(
        &self,
        cx: &mut App,
        work: impl FnOnce(Facts, &str) -> T + Send + 'static,
    ) -> Task<Option<T>> {
        let editor = self.editor.clone();
        cx.spawn(async move |cx| {
            let facts = editor.read_with(cx, QueryEditor::facts).ok()?;
            let work = cx.background_spawn(async move {
                let sql = facts.text.to_string();
                work(facts, &sql)
            });
            Some(work.await)
        })
    }
}

/// Runs `act` with everything about a text that is needed to know its names.
fn with_script<T>(facts: &Facts, sql: &str, act: impl FnOnce(&Script) -> T) -> T {
    let nothing = Catalog::default();
    act(&Script {
        sql,
        statements: &facts.dialect.split(sql),
        dialect: facts.dialect,
        catalog: facts.catalog.as_deref().unwrap_or(&nothing),
        search_path: facts.path.as_deref().unwrap_or_default(),
    })
}

/// Everything that can be done at a place, without doubles.
fn changes(facts: &Facts, sql: &str, range: Range<usize>) -> Vec<(String, Change)> {
    let mut changes: Vec<(String, Change)> = Vec::new();
    let mut add = |title: String, edits, cursor| {
        if changes.iter().all(|(other, _)| *other != title) {
            let length = sql.len();
            changes.push((
                title,
                Change {
                    edits,
                    cursor,
                    length,
                },
            ));
        }
    };
    for fix in fixes_at(facts, sql, range.clone()) {
        add(fix.title, fix.edits, fix.cursor);
    }
    let actions = with_script(facts, sql, |script| script.actions(range.end));
    for action in actions {
        add(action.title, action.edits, None);
    }
    changes
}

fn apply(state: &Entity<EditorState>, change: &Change, window: &mut Window, cx: &mut App) {
    state.update(cx, |editor, cx| {
        // Typed on meanwhile.
        if editor.text().len() == change.length {
            apply_edits(editor, &change.edits, change.cursor, window, cx);
        }
    });
}

impl CodeActionProvider for Provider {
    fn id(&self) -> SharedString {
        "otterbase".into()
    }

    fn code_actions(
        &self,
        _: Entity<EditorState>,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let work = self.work(cx, move |facts, sql| changes(&facts, sql, range));
        let this = self.editor.clone();
        cx.spawn(async move |cx| {
            let changes = work.await.unwrap_or_default();
            if changes.is_empty() {
                // Otherwise the keys would seem to be broken.
                let _ = this.update(cx, |_, cx| {
                    notices::info("Nothing to change here", "", cx);
                });
            }
            let actions = changes.into_iter().map(|(title, change)| CodeAction {
                title,
                data: serde_json::to_value(change).ok(),
                ..CodeAction::default()
            });
            Ok(actions.collect())
        })
    }

    fn perform_code_action(
        &self,
        state: Entity<EditorState>,
        action: CodeAction,
        _: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let change = action
            .data
            .and_then(|data| serde_json::from_value(data).ok());
        if let Some(change) = change {
            // The menu still has the editor in use.
            window.defer(cx, move |window, cx| apply(&state, &change, window, cx));
        }
        Task::ready(Ok(()))
    }
}

impl HoverProvider for Provider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        // A problem says more than the name it is about.
        let rope = text.clone();
        let editor = self.editor.clone();
        let work = self.work(cx, move |facts, sql| {
            with_script(&facts, sql, |script| script.describe(offset))
        });
        cx.spawn(async move |cx| {
            let has_problem = editor.read_with(cx, |this, _| this.has_problem_at(offset));
            if has_problem.unwrap_or(true) {
                return Ok(None);
            }
            let Some(found) = work.await.flatten() else {
                return Ok(None);
            };
            let start = rope.offset_to_position(found.range.start);
            let end = rope.offset_to_position(found.range.end);
            Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: as_markdown(&found),
                }),
                range: Some(lsp_types::Range::new(start, end)),
            }))
        })
    }
}

fn as_markdown(found: &Description) -> String {
    let mut parts = vec![markdown(&found.title)];
    if !found.code.is_empty() {
        // Longer than any fence in the code.
        parts.push(format!("`````sql\n{}\n`````", found.code));
    }
    if let Some(comment) = &found.comment {
        parts.push(markdown(comment));
    }
    parts.join("\n\n")
}

impl DefinitionProvider for Provider {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<LocationLink>>> {
        let (rope, this) = (text.clone(), self.editor.clone());
        let work = self.work(cx, move |facts, sql| {
            let found = with_script(&facts, sql, |script| script.definition(offset))?;
            let (range, target) = found;
            let target = match (target, &facts.catalog) {
                (Target::Object(object), Some(catalog)) => {
                    Target::Object(with_page(object, catalog)?)
                }
                (target, _) => target,
            };
            Some((range, target))
        });
        cx.spawn(async move |cx| {
            let Some((range, target)) = work.await.flatten() else {
                return Ok(Vec::new());
            };
            let place = |range: Range<usize>| {
                lsp_types::Range::new(
                    rope.offset_to_position(range.start),
                    rope.offset_to_position(range.end),
                )
            };
            let (uri, target) = match target {
                // The scheme only has to be another one than those of objects.
                Target::Place(range) => ("otterbase-text:".to_owned(), place(range)),
                Target::Object(object) => {
                    let id = this.update(cx, |this, cx| this.link_to(object, cx))?;
                    let Some(id) = id else {
                        return Ok(Vec::new());
                    };
                    (format!("{SCHEME}:{id}"), place(0..0))
                }
            };
            Ok(vec![LocationLink {
                origin_selection_range: Some(place(range)),
                target_uri: Uri::from_str(&uri)?,
                target_range: target,
                target_selection_range: target,
            }])
        })
    }
}

/// The object whose tab shows this one: a column is shown with its table.
fn with_page(object: ObjectRef, catalog: &Catalog) -> Option<ObjectRef> {
    match object.kind {
        ObjectKind::Schema => None,
        ObjectKind::Column => {
            let kind = ObjectKind::Relation(catalog.relation(&object.name)?.kind);
            Some(ObjectRef::new(kind, object.name))
        }
        _ => Some(object),
    }
}

impl QueryEditor {
    fn has_problem_at(&self, offset: usize) -> bool {
        let mut problems = self.problems();
        problems.any(|one| one.range.start <= offset && offset <= one.range.end)
    }

    fn link_to(&mut self, object: ObjectRef, cx: &Context<Self>) -> Option<u64> {
        let connection = self.next_connection(cx)?;
        let id = self.links.back().map_or(0, |(id, ..)| id + 1);
        self.links.push_back((id, connection, object));
        if self.links.len() > 20 {
            self.links.pop_front();
        }
        Some(id)
    }

    pub(super) fn show_fixes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        window.dispatch_action(Box::new(ToggleCodeActions), cx);
    }

    pub(super) fn show_description(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.show_hover(window, cx));
    }

    pub(super) fn go_to_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let offset = self.editor.read(cx).cursor();
        let facts = self.facts(cx);
        cx.spawn_in(window, async move |this, cx| {
            let work = cx.background_spawn(async move {
                let sql = facts.text.to_string();
                let (_, target) = with_script(&facts, &sql, |script| script.definition(offset))?;
                Some(match (target, &facts.catalog) {
                    (Target::Object(object), Some(catalog)) => {
                        Target::Object(with_page(object, catalog)?)
                    }
                    (target, _) => target,
                })
            });
            let target = work.await;
            let _ = this.update_in(cx, |this, window, cx| match target {
                Some(Target::Place(range)) => this.go_to(range.start, window, cx),
                Some(Target::Object(object)) => {
                    if let Some(connection) = this.next_connection(cx) {
                        window.defer(cx, move |window, cx| {
                            object::open(connection, object, Page::Overview, window, cx);
                        });
                    }
                }
                None => notices::info(
                    "No definition found",
                    "Put the cursor on the name of a table, column, function, or alias.",
                    cx,
                ),
            });
        })
        .detach();
    }

    /// Lets all uses of the name at the cursor stand out, once it rests.
    pub(super) fn mark_uses_soon(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let (cursor, length) = (editor.cursor(), editor.text().len());
        if (cursor, length) == self.uses_at {
            return;
        }
        self.uses_at = (cursor, length);
        // The old ones would be wrong until then.
        let is_on_one = self
            .uses
            .get_ranges(cx)
            .iter()
            .any(|range| range.start <= cursor && cursor <= range.end);
        if !is_on_one {
            self.uses.clear(cx);
        }
        self.marking = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HIGHLIGHT_AFTER).await;
            let Ok(facts) = this.read_with(cx, Self::facts) else {
                return;
            };
            if facts.text.len() > super::problems::MAX_LENGTH {
                return;
            }
            let work = cx.background_spawn(async move {
                let sql = facts.text.to_string();
                with_script(&facts, &sql, |script| script.uses(cursor))
            });
            let uses = work.await;
            let _ = this.update(cx, |this, cx| {
                let editor = this.editor.read(cx);
                let is_selecting = !editor.selected_range().is_empty();
                let color = cx.theme().primary.opacity(0.18);
                // One that is alone needs no mark.
                let uses = uses.into_iter().take(MAX_MARKED);
                let mut marks: Vec<_> = uses
                    .map(|one| {
                        RangeDecoration::new(one.range)
                            .with_style(RangeDecorationStyle::Fill)
                            .with_color(color)
                    })
                    .collect();
                if marks.len() < 2 || is_selecting {
                    marks.clear();
                }
                this.uses.set(marks, cx);
            });
        });
    }

    /// Goes to the next place with the same name, or to the one before.
    pub(super) fn step_use(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.editor.read(cx).cursor();
        let facts = self.facts(cx);
        cx.spawn_in(window, async move |this, cx| {
            let work = cx.background_spawn(async move {
                let sql = facts.text.to_string();
                with_script(&facts, &sql, |script| script.uses(cursor))
            });
            let uses: Vec<_> = work.await.into_iter().map(|one| one.range).collect();
            let next = match forward {
                true => uses.iter().find(|one| one.start > cursor).or(uses.first()),
                false => uses.iter().rfind(|one| one.end < cursor).or(uses.last()),
            };
            if let Some(next) = next {
                let _ = this.update_in(cx, |this, window, cx| this.go_to(next.start, window, cx));
            }
        })
        .detach();
    }

    /// Asks for another name for what stands at the cursor. Names of the
    /// database lead to a preview of everything that has to change there.
    pub(super) fn rename_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let (offset, before) = (editor.cursor(), editor.text().clone());
        let facts = self.facts(cx);
        cx.spawn_in(window, async move |this, cx| {
            let work = cx.background_spawn(async move {
                let sql = facts.text.to_string();
                with_script(&facts, &sql, |script| {
                    let name = script.name_at(offset)?;
                    let count = script.uses(offset).len();
                    let text = sql[name.range.clone()].to_owned();
                    let is_local = script.is_local(&name);
                    Some((name, text, count, is_local))
                })
            });
            let found = work.await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Some((name, _, _, false)) => match name.symbol {
                    Symbol::Object(object) if object.kind != ObjectKind::Schema => {
                        let connection = this.next_connection(cx);
                        window.defer(cx, move |window, cx| {
                            if let Some(connection) = connection {
                                rename::start(connection, object, window, cx);
                            }
                        });
                    }
                    _ => notices::info(
                        "This can't be renamed here",
                        "It is neither a name of this script nor a table, column, or function \
                         that the database has.",
                        cx,
                    ),
                },
                Some((_, text, count, true)) => {
                    let title = format!("Rename in {}", ui::count(count, "place", "places"));
                    let text = text
                        .trim_start_matches([':', '$', '{'])
                        .trim_end_matches('}');
                    let this = cx.weak_entity();
                    let done = move |new: String, window: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| {
                            this.finish_rename(offset, &before, new, window, cx);
                        });
                    };
                    ui::ask_text(title, text.trim(), "Rename", done, window, cx);
                }
                None => notices::info(
                    "There is no name here",
                    "Put the cursor on an alias, a WITH query, a parameter, or an object.",
                    cx,
                ),
            });
        })
        .detach();
    }

    fn finish_rename(
        &mut self,
        offset: usize,
        before: &Rope,
        new: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.read(cx).text() != before {
            return;
        }
        let facts = self.facts(cx);
        let sql = facts.text.to_string();
        let edits = with_script(&facts, &sql, |script| script.rename(offset, &new));
        match edits {
            Ok(edits) => self.editor.update(cx, |editor, cx| {
                apply_edits(editor, &edits, None, window, cx);
            }),
            Err(why) => notices::info("Nothing was renamed", why, cx),
        }
    }

    /// Whether the statements in this tab go to the connection.
    pub fn works_on(&self, connection: Uuid, cx: &App) -> bool {
        self.next_connection(cx) == Some(connection)
    }

    /// Where the text names an object of the database, and that text.
    pub fn places_of(&self, object: &ObjectRef, cx: &App) -> Task<(Rope, Vec<Place>)> {
        let (facts, object) = (self.facts(cx), object.clone());
        let exact = { &facts.server }
            .as_ref()
            .is_none_or(|server| server.exact_table_names);
        cx.background_spawn(async move {
            let sql = facts.text.to_string();
            let found = with_script(&facts, &sql, |script| places(script, &object, exact));
            (facts.text, found)
        })
    }

    /// Writes something else at some places. Not if the text isn't the one in
    /// which they were found.
    pub fn replace_places(
        &mut self,
        before: &Rope,
        edits: &[(Range<usize>, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_same = self.editor.read(cx).text() == before;
        if is_same && !edits.is_empty() {
            self.editor.update(cx, |editor, cx| {
                apply_edits(editor, edits, None, window, cx);
            });
        }
        is_same || edits.is_empty()
    }

    #[cfg(test)]
    pub fn sql(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// Applies a fix that was chosen with the mouse.
    pub(super) fn apply_fix(
        &mut self,
        fix: &ApplyFix,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (facts, fix) = (self.facts(cx), fix.clone());
        cx.spawn_in(window, async move |this, cx| {
            let work = cx.background_spawn(async move {
                let sql = facts.text.to_string();
                let changes = changes(&facts, &sql, fix.at..fix.at);
                changes.into_iter().find(|(title, _)| *title == fix.title)
            });
            if let Some((_, change)) = work.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    apply(&this.editor, &change, window, cx);
                });
            }
        })
        .detach();
    }
}

/// The menu of the right mouse button, with the fixes for a problem first.
pub(super) fn context_menu(
    this: &WeakEntity<QueryEditor>,
    menu: NativeMenu,
    cx: &App,
) -> NativeMenu {
    let Some(this) = this.upgrade() else {
        return menu;
    };
    let editor = this.read(cx);
    let state = editor.editor.read(cx);
    let at = match state.context_menu_hit().map(|hit| hit.area) {
        Some(InputHitArea::Text { offset, .. }) => offset,
        _ => state.cursor(),
    };
    let mut menu = menu;
    let mut any = false;
    for one in editor.problems() {
        if one.range.start <= at && at <= one.range.end {
            for title in one.fixes.iter() {
                any = true;
                let action = ApplyFix {
                    title: title.clone(),
                    at,
                };
                menu = menu.menu(title.clone(), Box::new(action));
            }
        }
    }
    if any {
        menu = menu.separator();
    }
    let command = |id| Box::new(RunCommand { id });
    menu = menu
        .menu("Go to definition", command("query.definition"))
        .menu("Go to next use", command("query.next_use"))
        .menu("Rename…", command("query.rename_name"))
        .menu("Fixes and changes…", Box::new(ToggleCodeActions))
        .separator();
    menu.menu("Cut", Box::new(gpui_kit::base::input::Cut))
        .menu("Copy", Box::new(gpui_kit::base::input::Copy))
        .menu("Paste", Box::new(gpui_kit::base::input::Paste))
        .separator()
        .menu("Select all", Box::new(gpui_kit::base::input::SelectAll))
}
