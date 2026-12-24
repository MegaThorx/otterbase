//! Connects the editor's completion menu with the completion of the core.

use std::{ops::Range, rc::Rc, sync::Arc};

use anyhow::Result;
use gpui_kit::{
    component::input::{CompletionProvider, EditorState, Position, Rope, RopeExt as _},
    *,
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, Documentation, TextEdit,
};
use otterbase_core::{
    Dialect,
    catalog::Catalog,
    driver,
    sql::complete::{Completions, ItemKind, Request, complete},
};
use uuid::Uuid;

use super::{ALIASES, KEYWORDS, QueryEditor, SUGGEST, placeholders};
use crate::{
    features::snippets,
    state::{State, links},
};

/// Longer texts are only completed on request, as each key would make a copy.
const MAX_AUTOMATIC: usize = 2_000_000;

/// What is known about the place that a text belongs to.
#[derive(Clone, Default)]
pub struct Scope {
    pub connection: Option<Uuid>,
    /// The schemas whose names need no schema before them.
    pub search_path: Arc<[String]>,
    /// SQL that stands before the text, if it is only a part of a statement.
    pub before: String,
    /// In place of the catalog of the connection.
    pub catalog: Option<Arc<Catalog>>,
    /// In place of the dialect of the connection.
    pub dialect: Option<&'static dyn Dialect>,
}

type FindScope = Rc<dyn Fn(&App) -> Option<Scope>>;
type Tell = Rc<dyn Fn(Vec<Follow>, &mut App)>;

/// Completes in any editor that can say what its text is about.
pub struct Provider {
    scope: FindScope,
    /// Hears what has to follow after an item was inserted.
    follow: Tell,
}

impl Provider {
    pub fn new(scope: impl Fn(&App) -> Option<Scope> + 'static) -> Self {
        Self {
            scope: Rc::new(scope),
            follow: Rc::new(|_, _| {}),
        }
    }

    pub fn for_query(editor: WeakEntity<QueryEditor>) -> Self {
        let asked = editor.clone();
        let mut this = Self::new(move |cx| {
            let scope = asked.read_with(cx, |editor, cx| editor.completion_scope(cx));
            let (connection, search_path) = scope.ok()?;
            Some(Scope {
                connection,
                search_path,
                ..Scope::default()
            })
        });
        this.follow = Rc::new(move |follow, cx| {
            let _ = editor.update(cx, |editor, _| editor.follow = follow);
        });
        this
    }

    pub fn attach(self, editor: &mut EditorState) {
        let lsp = editor.lsp_mut();
        lsp.completion_provider = Some(Rc::new(self));
        lsp.set_completion_highlighter(Rc::new(highlight));
    }
}

/// What still has to happen after an item was inserted, since the menu can
/// only insert plain text.
#[derive(Debug, Clone, PartialEq)]
pub struct Follow {
    pub text: String,
    /// Places in the text to go to one after another. Those that stand
    /// together are edited at once.
    pub stops: Vec<Vec<Range<usize>>>,
}

impl CompletionProvider for Provider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let automatic = trigger.trigger_kind != CompletionTriggerKind::INVOKED;
        if automatic && text.len() > MAX_AUTOMATIC {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        }
        let (text, scope, tell) = (text.clone(), self.scope.clone(), self.follow.clone());
        // Whoever asks may be changing the tab right now, so it is read later.
        cx.spawn(async move |cx| {
            let work = cx.update(|cx| find(scope(cx)?, text, offset, automatic, cx));
            let (items, follow) = match work {
                Some(work) => work.await,
                None => Default::default(),
            };
            cx.update(|cx| tell(follow, cx));
            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, _: usize, text: &str, cx: &mut App) -> bool {
        let typed_name =
            |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '"' | '`' | ' ' | '(');
        SUGGEST.get(cx) && text.chars().count() == 1 && text.chars().all(typed_name)
    }
}

/// Collects what is known and searches it on another thread.
pub(in crate::features) fn find(
    scope: Scope,
    text: Rope,
    offset: usize,
    automatic: bool,
    cx: &mut App,
) -> Option<Task<(Vec<CompletionItem>, Vec<Follow>)>> {
    let Scope {
        connection,
        search_path,
        before,
        catalog,
        dialect,
    } = scope;
    // Virtual keys are as good for joins as real ones.
    let linked = match catalog {
        Some(_) => None,
        None => connection.and_then(|id| links::linked(id, cx)),
    };
    let state = State::global(cx);
    let connections = state.connections.read(cx);
    // Keywords are the same everywhere, so any dialect is better than none.
    let dialect = dialect
        .or_else(|| connections.dialect(connection?))
        .or_else(|| Some(driver::by_id("postgres")?.dialect()))?;
    let (keywords, aliases) = (KEYWORDS.get(cx), ALIASES.get(cx));
    let snippets = snippets::abbreviations(connection, cx);
    Some(cx.background_spawn(async move {
        let sql = text.to_string();
        let whole = format!("{before}{sql}");
        let catalog = catalog.or_else(|| Some(linked?.catalog().clone()));
        let mut found = complete(&Request {
            sql: &whole,
            offset: before.len() + offset,
            dialect,
            catalog: &catalog.unwrap_or_default(),
            search_path: &search_path,
            keywords,
            aliases,
        });
        found.range = found.range.start.saturating_sub(before.len())
            ..found.range.end.saturating_sub(before.len());
        let typed = &sql[found.range.start..offset];
        if automatic && !worth_showing(&found, typed, &sql[..found.range.start]) {
            return (Vec::new(), Vec::new());
        }
        let range =
            text.offset_to_position(found.range.start)..text.offset_to_position(found.range.end);
        let mut follow = Vec::new();
        let mut items = Vec::new();
        for snippet in &snippets {
            let is_start = !typed.is_empty() && snippet.abbreviation.starts_with(typed);
            if !is_start
                || !sql[..found.range.start].ends_with([' ', '\n', '\t', '(', ';', ','])
                    && found.range.start > 0
            {
                continue;
            }
            let (text, stops) = placeholders::expand(&snippet.sql);
            let mut new = item(
                snippet.abbreviation.clone(),
                CompletionItemKind::SNIPPET,
                text.clone(),
                &range,
            );
            new.data = Some((0..typed.len()).collect::<Vec<_>>().into());
            new.detail = Some(snippet.name.clone());
            items.push(new);
            if !stops.is_empty() {
                follow.push(Follow { text, stops });
            }
        }
        for found in found.items {
            let matched = found.matched;
            if let Some(cursor) = found.cursor {
                follow.push(Follow {
                    text: found.insert.clone(),
                    stops: vec![vec![cursor..cursor]],
                });
            }
            let mut new = item(found.label, kind(found.kind), found.insert, &range);
            new.data = Some(matched.into());
            new.detail = Some(found.detail).filter(|detail| !detail.is_empty());
            new.documentation = found.comment.map(Documentation::String);
            items.push(new);
        }
        (items, follow)
    }))
}

/// Which parts of a label stand out: the letters that were typed. The kit only
/// knows the word before the cursor, not what was matched with it.
pub fn highlight(_: &str, item: &CompletionItem) -> Vec<Range<usize>> {
    let matched = item.data.as_ref().and_then(|data| data.as_array());
    let starts = matched.into_iter().flatten().filter_map(|at| at.as_u64());
    starts
        .filter_map(|at| {
            let at = at as usize;
            let letter = item.label.get(at..)?.chars().next()?;
            Some(at..at + letter.len_utf8())
        })
        .collect()
}

/// Whether to open the menu although nobody asked for it.
fn worth_showing(found: &Completions, typed: &str, before: &str) -> bool {
    if typed.is_empty() {
        // Only where the next word can't be anything but a name.
        let word = before.trim_end();
        let words = ["from", "join", "on", "into", "update"];
        let last = word.rsplit(|c: char| !c.is_alphanumeric()).next();
        return before.ends_with('.')
            || (before.ends_with(' ')
                && last.is_some_and(|last| words.iter().any(|w| last.eq_ignore_ascii_case(w))));
    }
    // Don't take Enter away from a word that is complete.
    let typed = typed.trim_matches('"');
    !found
        .items
        .first()
        .is_some_and(|first| first.label.eq_ignore_ascii_case(typed))
}

fn item(
    label: String,
    kind: CompletionItemKind,
    insert: String,
    range: &Range<Position>,
) -> CompletionItem {
    CompletionItem {
        label,
        kind: Some(kind),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
            range: lsp_types::Range::new(range.start, range.end),
            new_text: insert,
        })),
        ..CompletionItem::default()
    }
}

fn kind(kind: ItemKind) -> CompletionItemKind {
    match kind {
        ItemKind::Keyword => CompletionItemKind::KEYWORD,
        ItemKind::Schema => CompletionItemKind::MODULE,
        ItemKind::Table | ItemKind::Cte => CompletionItemKind::CLASS,
        ItemKind::View => CompletionItemKind::INTERFACE,
        ItemKind::Alias => CompletionItemKind::VARIABLE,
        ItemKind::Column | ItemKind::Columns => CompletionItemKind::FIELD,
        ItemKind::Function => CompletionItemKind::FUNCTION,
        ItemKind::Type => CompletionItemKind::TYPE_PARAMETER,
        ItemKind::Join => CompletionItemKind::REFERENCE,
    }
}
