//! The window around the features: the title bar, the dock with its tabs and
//! panels, and the waterline. It saves and restores all of them.

mod commands;
mod content;
mod document_tab;
mod documents;
mod groups;
mod layout;
mod notices;
mod skin;
mod start;
mod title_bar;
mod tool_panel;
mod waterline;
mod workspace;

pub use commands::register;
pub use content::Content;
#[cfg(test)]
pub use documents::unkept;
pub use documents::{
    Documents, active, active_tab, all, contents, find, focus_active, open, open_beside, show,
    show_content, show_single,
};
pub use groups::is_split;
#[cfg(test)]
pub use groups::shown_contents;
pub use start::start;
pub use tool_panel::{focus_tool, register_tool, show_tool, tool};
pub use waterline::MOVES as WATER_MOVES;
pub use workspace::Workspace;

use gpui_kit::{AnyWindowHandle, App, Entity, Global, base::dock::DockArea};

/// The parts of the window that features can reach through the functions of
/// this module.
struct Shell {
    dock: Entity<DockArea>,
    documents: Entity<Documents>,
    window: AnyWindowHandle,
}

impl Global for Shell {}

pub fn documents(cx: &App) -> Entity<Documents> {
    cx.global::<Shell>().documents.clone()
}

/// The main window, for code that has none at hand. It can't be updated from
/// inside its own update, so use `cx.defer`.
pub fn window(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<Shell>().map(|shell| shell.window)
}

fn dock(cx: &App) -> Entity<DockArea> {
    cx.global::<Shell>().dock.clone()
}
