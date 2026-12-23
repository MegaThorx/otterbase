//! Moving around with the keyboard, and scrolling while the mouse drags.

use std::time::Duration;

use gpui_kit::{prelude::*, *};

use super::{GridView, cell_editor, selection::Unit};

/// The key context around every grid. Commands for grids use [`ROWS`].
pub const CONTEXT: &str = "Grid";

/// Where the rows have the focus, or a field inside them.
pub const ROWS: &str = "Grid > DataTable";

#[derive(Clone, Copy, Debug, PartialEq)]
enum To {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    FirstColumn,
    LastColumn,
    FirstRow,
    LastRow,
    /// To the next cell in reading order, or the one before.
    Next,
    Previous,
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = grid, no_json)]
struct Move {
    to: To,
    extend: bool,
}

actions!(grid, [SelectAll, SelectRows, Leave, Edit]);

/// What the keys bound here do, for showing it.
pub const KEYS: &[(&str, &[&str])] = &[
    ("Go to the next cell", &["left", "right", "up", "down"]),
    ("Go through the cells one by one", &["tab", "shift-tab"]),
    ("Go up or down a page", &["pageup", "pagedown"]),
    (
        "Go to the first or last column",
        &["home", "end", "secondary-left", "secondary-right"],
    ),
    (
        "Go to the first or last row",
        &[
            "secondary-home",
            "secondary-end",
            "secondary-up",
            "secondary-down",
        ],
    ),
    (
        "Select up to the next cell",
        &["shift-left", "shift-right", "shift-up", "shift-down"],
    ),
    (
        "Select up to a page further",
        &["shift-pageup", "shift-pagedown"],
    ),
    (
        "Select up to the first or last column",
        &[
            "shift-home",
            "shift-end",
            "secondary-shift-left",
            "secondary-shift-right",
        ],
    ),
    (
        "Select up to the first or last row",
        &[
            "secondary-shift-home",
            "secondary-shift-end",
            "secondary-shift-up",
            "secondary-shift-down",
        ],
    ),
    ("Select all cells", &["secondary-a"]),
    ("Select whole rows", &["shift-space"]),
    ("Select less", &["escape"]),
    ("Edit the cell", &["enter"]),
];

/// Call this after the toolkit has bound its own keys: later bindings win.
pub fn bind(cx: &mut App) {
    let moves = [
        ("up", To::Up),
        ("down", To::Down),
        ("left", To::Left),
        ("right", To::Right),
        ("pageup", To::PageUp),
        ("pagedown", To::PageDown),
        ("home", To::FirstColumn),
        ("end", To::LastColumn),
        ("secondary-home", To::FirstRow),
        ("secondary-end", To::LastRow),
        ("secondary-up", To::FirstRow),
        ("secondary-down", To::LastRow),
        ("secondary-left", To::FirstColumn),
        ("secondary-right", To::LastColumn),
    ];
    for (key, to) in moves {
        let shifted = match key.strip_prefix("secondary-") {
            Some(key) => format!("secondary-shift-{key}"),
            None => format!("shift-{key}"),
        };
        bind_key(key, Move { to, extend: false }, cx);
        bind_key(&shifted, Move { to, extend: true }, cx);
    }
    let next = |to| Move { to, extend: false };
    bind_key("tab", next(To::Next), cx);
    bind_key("shift-tab", next(To::Previous), cx);
    bind_key("secondary-a", SelectAll, cx);
    bind_key("shift-space", SelectRows, cx);
    bind_key("escape", Leave, cx);
    bind_key("enter", Edit, cx);
    cell_editor::bind(cx);
}

/// Unlike `KeyBinding::new`, this knows which key `secondary` is.
fn bind_key(keys: &str, action: impl Action, cx: &mut App) {
    let context = KeyBindingContextPredicate::parse(ROWS).ok().map(Into::into);
    let binding = KeyBinding::load(keys, Box::new(action), context, false, None, cx);
    debug_assert!(binding.is_ok(), "{keys}");
    cx.bind_keys(binding.ok());
}

impl GridView {
    /// Rows and columns on the screen.
    pub(super) fn size(&self, cx: &App) -> (usize, usize) {
        let model = self.model(cx);
        (model.rows(), model.shown.len())
    }

    pub(super) fn go(&mut self, to: Then, extend: bool, cx: &mut Context<Self>) {
        self.step(
            match to {
                Then::Up => To::Up,
                Then::Down => To::Down,
                Then::Left => To::Previous,
                Then::Right => To::Next,
                Then::Stay => return,
            },
            extend,
            cx,
        );
    }

    fn step(&mut self, to: To, extend: bool, cx: &mut Context<Self>) {
        let (rows, columns) = self.size(cx);
        if rows == 0 || columns == 0 {
            return;
        }
        let page = self.table.read(cx).visible_range().rows().len();
        let page = page.saturating_sub(2).max(1);
        let selection = &self.grid(cx).selection;
        let Some((row, column)) = selection.head() else {
            return self.select_cell(0, 0, cx);
        };
        let (last_row, last_column) = (rows - 1, columns - 1);
        let (row, column) = (row.min(last_row), column.min(last_column));
        let (row, column) = match to {
            To::Up => (row.saturating_sub(1), column),
            To::Down => ((row + 1).min(last_row), column),
            To::Left => (row, column.saturating_sub(1)),
            To::Right => (row, (column + 1).min(last_column)),
            To::PageUp => (row.saturating_sub(page), column),
            To::PageDown => ((row + page).min(last_row), column),
            To::FirstColumn => (row, 0),
            To::LastColumn => (row, last_column),
            To::FirstRow => (0, column),
            To::LastRow => (last_row, column),
            To::Next if column < last_column => (row, column + 1),
            To::Next if row < last_row => (row + 1, 0),
            To::Previous if column > 0 => (row, column - 1),
            To::Previous if row > 0 => (row - 1, last_column),
            To::Next | To::Previous => (row, column),
        };
        match extend {
            true => {
                self.change_grid(cx, |grid| grid.selection.extend(row, column));
                self.reveal(row, column, cx);
            }
            false => self.select_cell(row, column, cx),
        }
    }

    /// Selects one cell and brings it into view.
    pub fn select_cell(&mut self, row: usize, place: usize, cx: &mut Context<Self>) {
        self.change_grid(cx, |grid| grid.selection.select(Unit::Cells, row, place));
        self.reveal(row, place, cx);
    }

    pub(super) fn reveal(&mut self, row: usize, place: usize, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            table
                .vertical_scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
            table.scroll_to_col(place + 1, cx);
            cx.notify();
        });
    }

    pub(super) fn is_editing(&self, cx: &App) -> bool {
        self.grid(cx).editor.is_some()
    }

    /// Listens for keys and for the mouse beyond the edges.
    pub(super) fn on_keys(&self, element: Div, cx: &mut Context<Self>) -> Div {
        element
            .key_context(CONTEXT)
            .on_action(
                cx.listener(|this, action: &Move, _, cx| match this.is_editing(cx) {
                    true => cx.propagate(),
                    false => this.step(action.to, action.extend, cx),
                }),
            )
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.change_grid(cx, |grid| grid.selection.select_all());
            }))
            .on_action(cx.listener(|this, _: &SelectRows, _, cx| {
                let head = this.grid(cx).selection.head();
                if let Some((row, column)) = head.filter(|_| !this.is_editing(cx)) {
                    this.change_grid(cx, |grid| grid.selection.select(Unit::Rows, row, column));
                }
            }))
            .on_action(cx.listener(|this, _: &Leave, _, cx| {
                // Back to a single cell, and then to nothing.
                let (rows, columns) = this.size(cx);
                this.change_grid(cx, |grid| {
                    let head = grid.selection.head();
                    match head.filter(|_| grid.selection.is_range(rows, columns)) {
                        Some((row, column)) => {
                            grid.selection.select(Unit::Cells, row, column);
                        }
                        None => grid.selection.clear(),
                    }
                });
            }))
            .on_action(
                cx.listener(|this, _: &Edit, window, cx| match this.is_editing(cx) {
                    true => cx.propagate(),
                    false => this.edit_cell(None, window, cx),
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let is_rows = this.table.focus_handle(cx).is_focused(window);
                let modifiers = event.keystroke.modifiers;
                if !is_rows
                    || this.is_editing(cx)
                    || modifiers.control
                    || modifiers.platform
                    || modifiers.function
                    || this.grid(cx).selection.is_empty()
                {
                    return;
                }
                // Typing over a cell starts to edit it.
                let typed = event.keystroke.key_char.clone();
                if let Some(typed) = typed.filter(|text| !text.contains(char::is_control)) {
                    this.edit_cell(Some(typed), window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.stop_dragging(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.stop_dragging(cx);
                }),
            )
            .on_drag_edge(cx)
    }

    fn stop_dragging(&mut self, cx: &mut Context<Self>) {
        self.autoscroll = Task::ready(());
        if self.grid(cx).is_dragging {
            self.table.update(cx, |table, _| {
                table.delegate_mut().is_dragging = false;
            });
        }
    }

    /// Keeps extending the selection while the mouse is held above or below
    /// the rows.
    fn drag_beyond(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.grid(cx).is_dragging {
            return;
        }
        let handle = &self.table.read(cx).vertical_scroll_handle;
        let bounds = handle.0.borrow().base_handle.bounds();
        let beyond = if position.y < bounds.top() {
            -1
        } else if position.y > bounds.bottom() {
            1
        } else {
            self.autoscroll = Task::ready(());
            return;
        };
        let distance = match beyond < 0 {
            true => bounds.top() - position.y,
            false => position.y - bounds.bottom(),
        };
        let rows = 1 + (f32::from(distance) / 24.) as usize;
        self.autoscroll = cx.spawn(async move |this, cx| {
            loop {
                let moved = this.update(cx, |this, cx| {
                    let (count, _) = this.size(cx);
                    let head = this.grid(cx).selection.head();
                    let Some((row, column)) = head.filter(|_| count > 0) else {
                        return;
                    };
                    let row = match beyond < 0 {
                        true => row.saturating_sub(rows),
                        false => row.saturating_add(rows).min(count - 1),
                    };
                    this.change_grid(cx, |grid| grid.selection.extend(row, column));
                    this.table.update(cx, |table, _| {
                        table
                            .vertical_scroll_handle
                            .scroll_to_item(row, ScrollStrategy::Nearest);
                    });
                });
                if moved.is_err() {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
            }
        });
    }
}

pub(super) use super::cell_editor::Then;

trait DragEdge {
    fn on_drag_edge(self, cx: &mut Context<GridView>) -> Self;
}

impl DragEdge for Div {
    /// The mouse can leave the grid entirely, so this listens to the window.
    fn on_drag_edge(self, cx: &mut Context<GridView>) -> Self {
        let view = cx.entity();
        self.child(
            canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble
                            && event.dragging()
                            && view.read(cx).grid(cx).is_dragging
                        {
                            view.update(cx, |view, cx| view.drag_beyond(event.position, cx));
                        }
                    });
                },
            )
            .absolute()
            .size_0(),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{App, KeyBinding, TestAppContext};
    use otterbase_store::Store;

    use super::KEYS;
    use crate::{
        registry::{Registry, commands},
        tests::TestApp,
    };

    /// The user could only find out by accident about keys that aren't shown.
    #[gpui_kit::test]
    fn all_keys_are_shown(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        app.update(|_, cx| {
            let parse = |keys: &&str, cx: &App| {
                commands::parse(keys, cx)
                    .unwrap()
                    .unparse(cx.platform_info().os)
            };
            let shown = KEYS.iter().flat_map(|(_, keys)| *keys);
            let mut shown: Vec<_> = shown.map(|keys| parse(keys, cx)).collect();
            let is_ours = |binding: &&KeyBinding| binding.action().name().starts_with("grid::");
            let bindings = cx.key_bindings();
            let bindings = bindings.borrow();
            let bound = bindings.bindings().filter(is_ours);
            let mut bound: Vec<_> = bound
                .map(|binding| {
                    binding.keystrokes()[0]
                        .inner()
                        .unparse(cx.platform_info().os)
                })
                .collect();
            shown.sort();
            bound.sort();
            assert_eq!(shown, bound);
            // None of our own commands takes them away.
            for command in &Registry::global(cx).commands {
                if let (Some(keys), Some(_)) = (command.shortcut, command.context) {
                    let keys = commands::parse(keys, cx).unwrap();
                    let fixed = commands::fixed(command.id, &keys, cx);
                    assert_eq!(fixed.map(|fixed| fixed.title), None, "{}", command.id);
                }
            }
        });
    }
}
