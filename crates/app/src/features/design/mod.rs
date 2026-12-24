//! Designs tables, and edits the definitions of everything else.
//!
//! What a change takes is worked out by the core, as a plan. All plans are
//! run by [`runner`], which asks where that is needed, and says what came of
//! it.

mod actions;
mod dialog;
mod execute;
mod form;
mod known;
mod objects;
mod pane;
mod runner;
pub mod table;
mod templates;
#[cfg(test)]
mod tests;
pub mod text;

use crate::{
    registry::{Command, Menu, Registry},
    shell,
    state::State,
};

/// The key context of the designer and of the editor for definitions.
const CONTEXT: &str = "Design";

pub fn register(registry: &mut Registry) {
    registry.document::<table::TableDesigner>();
    registry.document::<text::DefinitionEditor>();
    actions::register(registry);
    registry.command(
        Command::new(
            "design.save",
            "Save the design or definition",
            |window, cx| {
                if let Some(tab) = shell::active::<table::TableDesigner>(cx) {
                    tab.update(cx, |tab, cx| tab.save_changes(window, cx));
                } else if let Some(tab) = shell::active::<text::DefinitionEditor>(cx) {
                    tab.update(cx, |tab, cx| tab.save_changes(window, cx));
                }
            },
        )
        .shortcut("secondary-s")
        .context(CONTEXT)
        .enabled(|cx| {
            shell::active::<table::TableDesigner>(cx).is_some()
                || shell::active::<text::DefinitionEditor>(cx).is_some()
        }),
    );
    registry.command(
        Command::new("design.new_table", "New table", |window, cx| {
            let active = State::global(cx).connections.read(cx).active();
            if let Some(connection) = active {
                table::create(connection, "public", window, cx);
            }
        })
        .menu(Menu::Connection, "3 new")
        .enabled(|cx| {
            let active = State::global(cx).connections.read(cx).active();
            active.is_some_and(|id| objects::is_open(id, cx))
        }),
    );
}
