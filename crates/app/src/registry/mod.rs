//! Where features plug in. Each feature gets the [`Registry`] once, at start,
//! and adds what it brings. Nothing here knows any feature by name.

pub mod commands;
mod documents;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;
mod settings;
mod status;
mod tools;
mod tree_actions;

use std::path::PathBuf;

use gpui_kit::{AnyElement, App, Global, Window};

pub use commands::{Command, FixedKeys, Menu, Place, RunCommand};
pub use documents::{Document, DocumentEvent, DocumentType, Saved};
pub use settings::{Setting, SettingRow, choice, number, pixels, segments, switch, text};
pub use status::{Side, StatusItem};
pub use tools::{Tool, ToolType};
pub use tree_actions::{TreeAction, TreeNode};

/// Runs once the window is open and settings and connections are loaded.
type Start = fn(&mut Window, &mut App);

#[derive(Default)]
pub struct Registry {
    pub commands: Vec<Command>,
    pub fixed_keys: Vec<FixedKeys>,
    pub documents: Vec<DocumentType>,
    pub tools: Vec<ToolType>,
    pub tree_actions: Vec<TreeAction>,
    pub tree_defaults: Vec<TreeAction>,
    pub settings: Vec<SettingRow>,
    pub status: Vec<StatusItem>,
    pub title: Vec<TitleItem>,
    pub starts: Vec<Start>,
    /// What happens to files that are dropped on the window.
    pub files: Vec<OpenFiles>,
}

/// Draws something, or nothing if there is nothing to say.
pub type TitleItem = fn(&mut Window, &mut App) -> Option<AnyElement>;

pub type OpenFiles = fn(&[PathBuf], &mut Window, &mut App);

impl Global for Registry {}

impl Registry {
    pub fn global(cx: &App) -> &Self {
        cx.global()
    }

    pub fn command(&mut self, command: Command) {
        self.commands.push(command);
    }

    /// Keys that a view binds by itself, so that the user learns of them.
    pub fn fixed_keys(&mut self, keys: FixedKeys) {
        self.fixed_keys.push(keys);
    }

    /// A type of tab. It comes back after a restart.
    pub fn document<T: Document>(&mut self) {
        self.documents.push(DocumentType::of::<T>());
    }

    /// A panel at the side or the bottom, and the command that shows it.
    pub fn tool<T: Tool>(&mut self) {
        self.tools.push(ToolType::of::<T>());
        self.commands.push(tools::command::<T>());
    }

    /// An entry in the context menu of the object tree.
    pub fn tree_action(&mut self, action: TreeAction) {
        self.tree_actions.push(action);
    }

    /// What a double click or Enter does on rows of the object tree that have
    /// no better action. It isn't in the menu.
    pub fn default_tree_action(&mut self, action: TreeAction) {
        self.tree_defaults.push(action);
    }

    /// A row in the settings.
    pub fn setting(&mut self, row: SettingRow) {
        self.settings.push(row);
    }

    /// Something in the bar at the top of the window, next to the main menu.
    /// It is drawn again when connections or tabs change.
    pub fn title(&mut self, item: TitleItem) {
        self.title.push(item);
    }

    /// Something in the water at the bottom of the window.
    pub fn status(&mut self, item: StatusItem) {
        self.status.push(item);
    }

    pub fn on_start(&mut self, start: Start) {
        self.starts.push(start);
    }

    pub fn on_files(&mut self, open: OpenFiles) {
        self.files.push(open);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::Registry;

    /// Features are written apart from each other, so nothing else would
    /// notice two of them picking the same name.
    #[test]
    fn names_and_shortcuts_are_unique() {
        let registry = crate::registry();
        fn unique<T: std::hash::Hash + Eq + std::fmt::Debug>(items: impl Iterator<Item = T>) {
            let mut seen = HashSet::new();
            for item in items {
                assert!(!seen.contains(&item), "{item:?} is used twice");
                seen.insert(item);
            }
        }
        let Registry { commands, .. } = &registry;
        unique(commands.iter().map(|command| command.id));
        unique(
            commands
                .iter()
                .filter_map(|c| Some((c.shortcut?, c.context))),
        );
        unique(registry.documents.iter().map(|document| document.kind));
        unique(registry.status.iter().map(|item| item.id));
    }
}
