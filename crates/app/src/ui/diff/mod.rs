//! Shows what differs between two databases, or between a model and a
//! database: a tree with all objects, and two definitions side by side.

mod lines;
mod tree;

use gpui_kit::{App, Hsla, assets::IconName};
use otterbase_core::compare::State;

use super::ActiveLook as _;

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
    let look = cx.look();
    match state {
        State::Missing => look.success,
        State::Extra => look.danger,
        State::Different => look.warning,
        State::Same => look.quiet,
    }
}

/// The same as [`state_sign`], for rows with other icons.
fn state_icon(state: State) -> IconName {
    match state {
        State::Missing => IconName::Plus,
        State::Extra => IconName::Minus,
        State::Different => IconName::Pencil,
        State::Same => IconName::Check,
    }
}
