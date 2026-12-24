//! Shows what differs between two databases, or between a model and a
//! database: a tree with all objects, and two definitions side by side.

mod lines;
mod tree;

use gpui_kit::{App, Hsla, component::ActiveTheme as _};
use otterbase_core::compare::State;

pub use lines::SideBySide;
pub use tree::{DiffTree, DiffTreeEvent};

/// Never only a color, as not everybody can tell them apart.
pub fn state_sign(state: State) -> &'static str {
    match state {
        State::Missing => "+",
        State::Extra => "−",
        State::Different => "≠",
        State::Same => "=",
    }
}

pub fn state_color(state: State, cx: &App) -> Hsla {
    let theme = cx.theme();
    match state {
        State::Missing => theme.success,
        State::Extra => theme.danger,
        State::Different => theme.warning,
        State::Same => theme.muted_foreground,
    }
}
