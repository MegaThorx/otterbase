//! Designs tables, and edits the definitions of everything else.
//!
//! What a change takes is worked out by the core, as a plan. All plans are
//! run by [`runner`], which asks where that is needed, and says what came of
//! it.

mod actions;
mod dialog;
pub mod execute;
pub mod form;
mod known;
mod objects;
pub mod pane;
pub mod runner;
pub mod table;
mod templates;
#[cfg(test)]
mod tests;
pub mod text;

pub use pane::{Pane, note, review};
pub use runner::{Runner, RunnerEvent, Work};

use gpui_kit::{App, SharedString};
use otterbase_core::{
    ddl::{DdlWriter, Features},
    driver,
};
use uuid::Uuid;

use crate::{
    features::object_tree,
    registry::{Command, Menu, Place, Registry},
    shell,
    state::State,
    ui,
};

/// Writes the SQL for changes. `None` for databases whose objects can't be
/// changed here yet: nothing of this is offered for them.
fn writer(connection: Uuid, cx: &App) -> Option<&'static dyn DdlWriter> {
    ui::ddl(connection, cx).filter(|ddl| ddl.can_alter())
}

/// Asks before something is offered that not every database has.
fn has(connection: Uuid, cx: &App, what: fn(&Features) -> bool) -> bool {
    writer(connection, cx).is_some_and(|ddl| what(&ddl.features()))
}

/// Says it for tabs that were opened all the same.
fn unavailable(connection: Uuid, cx: &App) -> Option<SharedString> {
    if ui::dialect(connection, cx).is_none() || writer(connection, cx).is_some() {
        return None;
    }
    let profile = State::global(cx).connections.read(cx).profile(connection)?;
    let name = driver::by_id(&profile.params.driver)?.name();
    Some(format!("Changing objects isn't available for {name} yet.").into())
}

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
        .place(Place::new("In a design or definition", |cx| {
            shell::active::<table::TableDesigner>(cx).is_some()
                || shell::active::<text::DefinitionEditor>(cx).is_some()
        })),
    );
    registry.command(
        Command::new("design.new_table", "New table", |window, cx| {
            let active = State::global(cx).connections.read(cx).active();
            if let Some(connection) = active {
                let schema = object_tree::schema(connection, cx);
                table::create(connection, &schema.unwrap_or_default(), window, cx);
            }
        })
        .menu(Menu::Connection, "3 new")
        .place(Place::new("With an open connection", |cx| {
            let active = State::global(cx).connections.read(cx).active();
            active.is_some_and(|id| objects::is_open(id, cx))
        })),
    );
}
