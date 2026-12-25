//! Small things that say something about what they stand next to.

use gpui_kit::{assets::IconName, component::h_flex, component::kbd::Kbd, prelude::*, *};

use super::{ActiveLook as _, Letters as _, size};
use crate::registry::commands;

/// What a [`tag`] is about.
#[allow(dead_code, reason = "for the pages")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// Production, and what is dangerous.
    Danger,
    /// Staging, and what to be careful with.
    Warning,
    /// Development, and what went well.
    Good,
    /// Keys of tables.
    Key,
    /// What holds rows.
    Rows,
}

/// A word in a pill.
pub fn tag(text: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let look = cx.look();
    let (background, color) = match tone {
        Tone::Plain => (look.raised, look.text),
        Tone::Danger => (look.danger, look.on_danger),
        Tone::Warning => (look.warning, look.on_warning),
        Tone::Good => look.development,
        Tone::Key => look.key_tag,
        Tone::Rows => look.row_tag,
    };
    h_flex()
        .flex_shrink_0()
        .h(size(20.))
        .px(size(8.))
        .rounded(size(10.))
        .bg(background)
        .text_color(color)
        .title_font()
        .text_size(size(11.5))
        .line_height(relative(1.))
        .whitespace_nowrap()
        .child(text.into())
}

/// The names of keys on the keyboard.
pub fn keys(text: impl Into<SharedString>, cx: &App) -> Div {
    let look = cx.look();
    h_flex()
        .flex_shrink_0()
        .h(size(20.))
        .px(size(6.))
        .rounded(size(6.))
        .bg(look.raised)
        .text_color(look.shortcut)
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(size(11.5))
        .line_height(relative(1.))
        .whitespace_nowrap()
        .child(text.into())
}

/// The keys of a command, if it has any.
pub fn keys_of(command: &str, cx: &App) -> Option<Div> {
    let shortcut = commands::shortcut(command, cx)?;
    Some(keys(Kbd::format(&shortcut), cx))
}

/// The color of an icon that stands for something in a database.
pub fn icon_color(icon: &IconName, cx: &App) -> Hsla {
    let look = cx.look();
    match icon {
        IconName::Table | IconName::Table2 | IconName::Eye | IconName::Grid3x3 => look.rows,
        IconName::SquareFunction
        | IconName::Zap
        | IconName::Workflow
        | IconName::TextAlignStart => look.code,
        IconName::KeyRound | IconName::Key | IconName::Folder | IconName::FolderOpen => look.key,
        IconName::Database => look.shortcut,
        _ => look.quiet,
    }
}
