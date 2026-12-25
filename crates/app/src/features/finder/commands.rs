//! All commands: first what works right now, the last ones used on top, then
//! the others with a word on where they work.

use std::ops::Range;

use gpui_kit::{App, Global, SharedString, Window};
use otterbase_core::catalog::fuzzy;

use crate::{
    registry::{Command, Registry, TreeAction, TreeNode, commands},
    state::State,
};

const RECENT: &str = "recent_commands";
const MAX_RECENT: usize = 12;

/// Ids of the commands that were run from here, the last one first.
#[derive(Default)]
struct Recent(Vec<String>);

impl Global for Recent {}

/// Reads what was used before the restart.
pub fn load(cx: &mut App) {
    let state = State::global(cx);
    let saved = state.store.layouts().get(RECENT);
    let connections = state.connections.downgrade();
    cx.set_global(Recent::default());
    cx.spawn(async move |cx| {
        let Ok(Some(saved)) = saved.recv().await else {
            return;
        };
        // It fails if the app has quit by now, which is fine.
        let _ = connections.update(cx, |_, cx| {
            let saved: Vec<String> = serde_json::from_value(saved).unwrap_or_default();
            let recent = &mut cx.global_mut::<Recent>().0;
            // What was used since then is newer.
            let new = saved.into_iter().filter(|id| !recent.contains(id));
            let new: Vec<_> = new.collect();
            recent.extend(new);
            recent.truncate(MAX_RECENT);
        });
    })
    .detach();
}

#[derive(Clone)]
pub enum Action {
    Command(Command),
    /// Something to do with the current object.
    Object(TreeAction, TreeNode),
}

#[derive(Clone)]
pub struct Entry {
    pub action: Action,
    pub title: SharedString,
    pub heading: &'static str,
    pub matched: Vec<Range<usize>>,
    /// Where it works, if that isn't here.
    pub elsewhere: Option<&'static str>,
    /// How well the title fits what was typed, as [`fuzzy`] counts it.
    pub fit: i32,
}

/// What can be done, with the object that the user is looking at first.
pub fn all(node: Option<&TreeNode>, cx: &App) -> Vec<Entry> {
    let registry = Registry::global(cx);
    let mut entries = Vec::new();
    if let Some(node) = node {
        let name = node_name(node, cx);
        let actions = registry.tree_actions.iter();
        let actions = actions.filter(|action| (action.applies)(node, cx));
        entries.extend(actions.map(|action| Entry {
            action: Action::Object(*action, node.clone()),
            title: format!("{}: {name}", action.title.trim_end_matches('…')).into(),
            heading: "This object",
            matched: Vec::new(),
            elsewhere: None,
            fit: 0,
        }));
    }
    let entry = |command: &Command, heading| Entry {
        action: Action::Command(*command),
        title: command.title.trim_end_matches('…').into(),
        heading,
        matched: Vec::new(),
        elsewhere: (!command.is_here(cx)).then_some(command.place.title),
        fit: 0,
    };
    // Opening the search from the search makes no sense.
    let commands = registry.commands.iter();
    let commands = commands.filter(|command| !command.id.starts_with("finder."));
    let (here, elsewhere): (Vec<&Command>, Vec<&Command>) =
        commands.partition(|command| command.is_here(cx));
    let recent = cx
        .try_global::<Recent>()
        .map_or(&[][..], |recent| &recent.0);
    let used = recent
        .iter()
        .filter_map(|id| here.iter().find(|command| command.id == *id));
    entries.extend(used.map(|command| entry(command, "Recent")));
    let mut sorted = |commands: Vec<&Command>, heading| {
        let mut sorted: Vec<_> = commands.iter().map(|one| entry(one, heading)).collect();
        sorted.sort_by(|a, b| a.title.cmp(&b.title));
        entries.extend(sorted);
    };
    let is_recent = |command: &&Command| recent.iter().any(|id| id == command.id);
    let others = here.into_iter().filter(|command| !is_recent(command));
    sorted(others.collect(), "Commands");
    sorted(elsewhere, "Commands for other places");
    entries
}

fn node_name(node: &TreeNode, cx: &App) -> String {
    match node {
        TreeNode::Object { object, .. } => object.short_name().to_owned(),
        TreeNode::Group { title, .. } => (*title).to_owned(),
        TreeNode::Folder(id) => {
            let connections = State::global(cx).connections.read(cx);
            let folder = connections.folder(*id);
            folder.map(|folder| folder.name.clone()).unwrap_or_default()
        }
        TreeNode::Connection(id) => {
            let connections = State::global(cx).connections.read(cx);
            let profile = connections.profile(*id);
            profile
                .map(|profile| profile.name.clone())
                .unwrap_or_default()
        }
    }
}

/// Entries whose title has every word, the best first. What doesn't work here
/// comes after everything that does.
pub fn filter(entries: &[Entry], text: &str) -> Vec<Entry> {
    let words: Vec<Vec<char>> = text
        .split_whitespace()
        .map(|word| word.to_lowercase().chars().collect())
        .collect();
    if words.is_empty() {
        return entries.to_vec();
    }
    let mut found: Vec<(i32, Entry)> = entries
        .iter()
        .filter_map(|entry| {
            let mut fit = 0;
            let mut matched = Vec::new();
            for word in &words {
                let (one, ranges) = fuzzy(&entry.title, word)?;
                fit += one;
                matched.extend(ranges);
            }
            let score = match entry.heading {
                "Recent" => fit + 100,
                _ => fit,
            };
            let entry = Entry {
                fit: fit / words.len() as i32,
                matched: merge(matched),
                heading: "",
                ..entry.clone()
            };
            Some((score, entry))
        })
        .collect();
    found.sort_by_key(|(score, entry)| (entry.elsewhere.is_some(), std::cmp::Reverse(*score)));
    found.into_iter().map(|(_, entry)| entry).collect()
}

/// Sorted, and none inside another, as drawing needs them.
fn merge(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

pub fn run(action: &Action, window: &mut Window, cx: &mut App) {
    match action {
        Action::Object(action, node) => (action.run)(node, window, cx),
        Action::Command(command) => {
            let recent = &mut cx.default_global::<Recent>().0;
            recent.retain(|id| id != command.id);
            recent.insert(0, command.id.to_owned());
            recent.truncate(MAX_RECENT);
            let recent = serde_json::json!(recent);
            drop(State::global(cx).store.layouts().set(RECENT, recent));
            commands::run(command.id, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &'static str, heading: &'static str) -> Entry {
        Entry {
            action: Action::Command(Command::new("x", title, |_, _| {})),
            title: title.into(),
            heading,
            matched: Vec::new(),
            elsewhere: None,
            fit: 0,
        }
    }

    #[test]
    fn every_word_has_to_be_there() {
        let entries = [
            entry("New query", "Recent"),
            entry("Run query", "Commands"),
            entry("Quit", "Commands"),
        ];
        let titles = |text: &str| -> Vec<String> {
            let found = filter(&entries, text);
            found.iter().map(|entry| entry.title.to_string()).collect()
        };
        assert_eq!(titles("query"), ["New query", "Run query"]);
        assert_eq!(titles("query run"), ["Run query"]);
        assert_eq!(titles("nq")[0], "New query");
        assert_eq!(titles("").len(), 3);
        assert!(titles("zebra").is_empty());
        assert_eq!(filter(&entries, "que quer")[0].matched, vec![4..8; 1]);

        // The best match is no use if it can't be run.
        let mut entries = entries.to_vec();
        entries[1].elsewhere = Some("In a query");
        entries.push(entry("Rename the running query", "Commands"));
        let found = filter(&entries, "run query");
        assert_eq!(found[0].title, "Rename the running query");
        assert_eq!(found[1].elsewhere, Some("In a query"));
    }
}
