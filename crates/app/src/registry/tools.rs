use gpui_kit::{App, Context, Focusable, Pixels, Render, Window, base::dock::DockPlacement, px};

use super::{Command, Menu};
use crate::shell;

/// A panel next to the documents, of which there is only one, such as the
/// object tree. The user can move and close it.
pub trait Tool: Render + Focusable + Sized {
    /// Never changes, because saved layouts refer to it.
    const ID: &'static str;
    const TITLE: &'static str;
    const PLACEMENT: DockPlacement;
    const SIZE: Pixels = px(260.);
    /// Whether it is there on the first start.
    const OPEN: bool = false;
    /// Whether its name is below the tabs even while it is closed. The others
    /// come when something calls for them.
    const OFFERED: bool = false;
    const SHORTCUT: Option<&'static str> = None;

    /// Whether something goes on in it, so that its name has to be in view.
    fn is_busy(_: &App) -> bool {
        false
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self;
}

#[derive(Clone, Copy)]
pub struct ToolType {
    pub id: &'static str,
    pub title: &'static str,
    pub offered: bool,
    pub placement: DockPlacement,
    pub size: Pixels,
    pub open: bool,
    pub is_busy: fn(&App) -> bool,
    pub register: fn(&mut App),
    pub show: fn(&mut Window, &mut App),
}

impl ToolType {
    pub(super) fn of<T: Tool>() -> Self {
        Self {
            id: T::ID,
            title: T::TITLE,
            offered: T::OFFERED,
            placement: T::PLACEMENT,
            size: T::SIZE,
            open: T::OPEN,
            is_busy: T::is_busy,
            register: shell::register_tool::<T>,
            show: shell::show_tool::<T>,
        }
    }
}

pub(super) fn command<T: Tool>() -> Command {
    let command = Command::new(T::ID, T::TITLE, |window, cx| {
        shell::show_tool::<T>(window, cx);
        shell::focus_tool::<T>(window, cx);
    });
    Command {
        shortcut: T::SHORTCUT,
        ..command.menu(Menu::View, "1 tools")
    }
}
