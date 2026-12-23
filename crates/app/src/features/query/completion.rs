//! Connects the editor's completion menu with the completion of the core.

use std::ops::Range;

use anyhow::Result;
use gpui_kit::{
    component::input::{CompletionProvider, Position, Rope, RopeExt as _},
    *,
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, Documentation, TextEdit,
};
use otterbase_core::{
    driver,
    sql::complete::{Completions, ItemKind, Request, complete},
};

use super::{ALIASES, KEYWORDS, QueryEditor, SUGGEST, placeholders};
use crate::{features::snippets, state::State};

/// Longer texts are only completed on request, as each key would make a copy.
const MAX_AUTOMATIC: usize = 2_000_000;

pub struct Provider {
    pub editor: WeakEntity<QueryEditor>,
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
        let (text, editor) = (text.clone(), self.editor.clone());
        // Whoever asks may be changing the tab right now, so it is read later.
        cx.spawn(async move |cx| {
            let work = cx.update(|cx| find(&editor, text, offset, automatic, cx));
            let (items, follow) = match work {
                Some(work) => work.await,
                None => Default::default(),
            };
            let _ = editor.update(cx, |editor, _| editor.follow = follow);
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
fn find(
    editor: &WeakEntity<QueryEditor>,
    text: Rope,
    offset: usize,
    automatic: bool,
    cx: &mut App,
) -> Option<Task<(Vec<CompletionItem>, Vec<Follow>)>> {
    let (connection, search_path) = editor
        .read_with(cx, |editor, _| editor.completion_scope())
        .ok()?;
    let state = State::global(cx);
    let catalog = connection.and_then(|id| state.catalogs.read(cx).catalog(id));
    let open = connection.and_then(|id| state.connections.read(cx).connection(id));
    // Keywords are the same everywhere, so any dialect is better than none.
    let dialect = open
        .map(|open| open.dialect())
        .or_else(|| Some(driver::by_id("postgres")?.dialect()))?;
    let (keywords, aliases) = (KEYWORDS.get(cx), ALIASES.get(cx));
    let snippets = snippets::abbreviations(connection, cx);
    Some(cx.background_spawn(async move {
        let sql = text.to_string();
        let found = complete(&Request {
            sql: &sql,
            offset,
            dialect,
            catalog: &catalog.unwrap_or_default(),
            search_path: &search_path,
            keywords,
            aliases,
        });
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
