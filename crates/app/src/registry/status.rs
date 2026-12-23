use gpui_kit::{AnyElement, App, Window};

/// Something in the status bar at the bottom of the window.
#[derive(Clone, Copy)]
pub struct StatusItem {
    pub id: &'static str,
    pub side: Side,
    /// Draws it, or nothing if there is nothing to say.
    pub render: fn(&mut Window, &mut App) -> Option<AnyElement>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}
