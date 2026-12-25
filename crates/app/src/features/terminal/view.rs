//! Draws a terminal and takes what the user types and does with the mouse.

use std::{cell::Cell, ops::Range, rc::Rc};

use alacritty_terminal::{
    grid::{Dimensions as _, Scroll},
    index::{Column, Line, Point as Place, Side},
    selection::SelectionType,
    term::TermMode,
};
use gpui_kit::{base::ScrollbarHandle, component::scroll::ScrollableElement as _, prelude::*, *};

use super::{
    keys::{self, Button, Mouse},
    screen::ScreenElement,
    session::{Screen, Session},
};
use crate::{
    registry::commands,
    shell,
    ui::{self, ActiveLook as _},
};

pub const CONTEXT: &str = "Terminal";
const PADDING: Pixels = px(14.);

pub struct TerminalView {
    pub session: Entity<Session>,
    pub focus: FocusHandle,
    pub scroll: ScrollPosition,
    /// Where the mouse is, while it is over the screen.
    pointer: Option<Point<Pixels>>,
    /// An address the user can open with a click right now.
    pub link: Option<Link>,
    /// The mouse selects text instead of going to the program.
    is_selecting: bool,
    /// What a wheel has moved so far of a whole line.
    wheel: f32,
    /// The place that the program heard of last.
    reported: Option<(usize, usize)>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    uri: String,
    pub start: Place,
    pub end: Place,
}

/// Where the screen is, and how large one character.
#[derive(Clone, Copy, Debug, Default)]
pub struct Layout {
    pub bounds: Bounds<Pixels>,
    pub cell: Size<Pixels>,
}

impl Layout {
    /// The column and line under a point, from 0, and the half of the
    /// character it is in.
    fn cell_at(&self, point: Point<Pixels>, columns: usize, lines: usize) -> (usize, usize, Side) {
        let place = point - self.bounds.origin;
        let column = (place.x / self.cell.width).max(0.);
        let line = (place.y / self.cell.height).max(0.);
        let side = match column.fract() < 0.5 {
            true => Side::Left,
            false => Side::Right,
        };
        if column as usize >= columns {
            return (columns - 1, (line as usize).min(lines - 1), Side::Right);
        }
        (column as usize, (line as usize).min(lines - 1), side)
    }
}

/// Lets the usual scrollbar move through the history.
#[derive(Clone)]
pub struct ScrollPosition {
    screen: Screen,
    pub layout: Rc<Cell<Layout>>,
}

impl ScrollbarHandle for ScrollPosition {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.layout.get().bounds
    }

    fn offset(&self) -> Point<Pixels> {
        let screen = self.screen.lock();
        let above = screen.history_size() - screen.grid().display_offset();
        point(px(0.), -(self.layout.get().cell.height * above as f32))
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        let height = self.layout.get().cell.height;
        if height <= px(0.) {
            return;
        }
        let mut screen = self.screen.lock();
        let above = (-offset.y / height).round().max(0.) as usize;
        let wanted = screen.history_size().saturating_sub(above);
        let delta = wanted as i32 - screen.grid().display_offset() as i32;
        screen.scroll_display(Scroll::Delta(delta));
    }

    fn content_size(&self) -> Size<Pixels> {
        let layout = self.layout.get();
        let history = self.screen.lock().history_size();
        let height = layout.bounds.size.height + layout.cell.height * history as f32;
        size(layout.bounds.size.width, height)
    }
}

impl TerminalView {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let this = cx.weak_entity();
        // Before any shortcut of the app gets them.
        let typed = cx.intercept_keystrokes(move |event, window, cx| {
            let _ = this.update(cx, |this, cx| {
                if this.focus.is_focused(window) && this.on_key(&event.keystroke, window, cx) {
                    cx.stop_propagation();
                }
            });
        });
        let gained = cx.on_focus(&focus, window, |this, _, cx| this.set_focused(true, cx));
        let lost = cx.on_blur(&focus, window, |this, _, cx| this.set_focused(false, cx));
        let changes = cx.observe(&session, |_, _, cx| cx.notify());
        let scroll = ScrollPosition {
            screen: session.read(cx).screen.clone(),
            layout: Rc::default(),
        };
        Self {
            session,
            focus,
            scroll,
            pointer: None,
            link: None,
            is_selecting: false,
            wheel: 0.,
            reported: None,
            _subscriptions: vec![typed, gained, lost, changes],
        }
    }

    fn set_focused(&mut self, is_focused: bool, cx: &mut Context<Self>) {
        self.session
            .update(cx, |session, cx| session.set_focused(is_focused, cx));
    }

    /// Whether the key was for the terminal.
    fn on_key(&mut self, keys: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Another shortcut may have been chosen for it.
        let is_ours = commands::shortcut(super::Terminals::COMMAND, cx)
            .is_some_and(|ours| ours.key == keys.key && ours.modifiers == keys.modifiers);
        if is_ours {
            // The same keys lead back again.
            shell::focus_active(window, cx);
            return true;
        }
        let session = self.session.read(cx);
        if keys::belongs_to_app(keys) || !session.composing.is_empty() {
            return false;
        }
        let mode = session.mode();
        let is_alone = !session.is_running();
        let modifiers = keys.modifiers;
        if modifiers.shift && !modifiers.control && !modifiers.alt {
            let scroll = match keys.key.as_str() {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                "home" => Some(Scroll::Top),
                "end" => Some(Scroll::Bottom),
                "insert" => {
                    self.paste(cx);
                    return true;
                }
                _ => None,
            };
            if let Some(scroll) = scroll.filter(|_| !mode.contains(TermMode::ALT_SCREEN)) {
                self.session
                    .update(cx, |session, cx| session.scroll(scroll, cx));
                return true;
            }
        }
        if modifiers.control && keys.key == "insert" {
            self.copy(cx);
            return true;
        }
        // Without a program the app may as well have its shortcuts.
        if is_alone {
            return false;
        }
        let Some(bytes) = keys::encode(keys, mode) else {
            return false;
        };
        self.session
            .update(cx, |session, cx| session.type_bytes(bytes, cx));
        true
    }

    pub fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.session.read(cx).selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.session
                .update(cx, |session, cx| session.paste(&text, cx));
        }
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.session.update(cx, Session::select_all);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.session.update(cx, Session::clear);
    }

    /// The place in the text under a point, the same on the screen, and the
    /// half of the character.
    fn place(&self, at: Point<Pixels>, cx: &App) -> (Place, (usize, usize), Side) {
        let screen = self.session.read(cx).screen.lock();
        let (columns, lines) = (screen.columns(), screen.screen_lines());
        let (column, line, side) = self.scroll.layout.get().cell_at(at, columns, lines);
        let offset = screen.grid().display_offset();
        let place = Place::new(Line(line as i32 - offset as i32), Column(column));
        (place, (column, line), side)
    }

    /// Whether the program got it. Holding shift keeps the mouse for us.
    fn report(
        &mut self,
        event: Mouse,
        at: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let session = self.session.read(cx);
        let mode = session.mode();
        if modifiers.shift || !mode.intersects(TermMode::MOUSE_MODE) || !session.is_running() {
            return false;
        }
        let (_, (column, line), _) = self.place(at, cx);
        if matches!(event, Mouse::Move(_)) && self.reported == Some((column, line)) {
            return true;
        }
        self.reported = Some((column, line));
        if let Some(bytes) = keys::mouse(event, column, line, modifiers, mode) {
            self.session.read(cx).report(bytes);
        }
        true
    }

    pub fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        if event.button == MouseButton::Left
            && event.modifiers.secondary(cx)
            && let Some(link) = &self.link
        {
            return cx.open_url(&link.uri);
        }
        let button = match event.button {
            MouseButton::Left => Button::Left,
            MouseButton::Middle => Button::Middle,
            MouseButton::Right => Button::Right,
            MouseButton::Navigate(_) => return,
        };
        if self.report(Mouse::Down(button), event.position, event.modifiers, cx) {
            // No menu of ours on top of the program's.
            cx.stop_propagation();
            return;
        }
        match button {
            Button::Left => {
                let (place, _, side) = self.place(event.position, cx);
                self.is_selecting = true;
                self.session.update(cx, |session, cx| {
                    if event.modifiers.shift && session.selected_text().is_some() {
                        return session.extend_selection(place, side, cx);
                    }
                    let how = match event.click_count {
                        2 => SelectionType::Semantic,
                        3 => SelectionType::Lines,
                        _ if event.modifiers.alt => SelectionType::Block,
                        _ => SelectionType::Simple,
                    };
                    session.select(how, place, side, cx);
                });
            }
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            Button::Middle => {
                if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
                    self.session
                        .update(cx, |session, cx| session.paste(&text, cx));
                }
            }
            _ => {}
        }
    }

    pub fn on_mouse_move(&mut self, event: &MouseMoveEvent, is_over: bool, cx: &mut Context<Self>) {
        self.pointer = is_over.then_some(event.position);
        self.find_link(event.modifiers, cx);
        if self.is_selecting {
            let bounds = self.scroll.layout.get().bounds;
            let (above, below) = (bounds.top(), bounds.bottom());
            let (place, _, side) = self.place(event.position, cx);
            self.session.update(cx, |session, cx| {
                if event.position.y < above {
                    session.scroll(Scroll::Delta(1), cx);
                } else if event.position.y > below {
                    session.scroll(Scroll::Delta(-1), cx);
                }
                session.extend_selection(place, side, cx);
            });
        } else if is_over {
            let held = event.pressed_button.and_then(|button| match button {
                MouseButton::Left => Some(Button::Left),
                MouseButton::Middle => Some(Button::Middle),
                MouseButton::Right => Some(Button::Right),
                MouseButton::Navigate(_) => None,
            });
            self.report(Mouse::Move(held), event.position, event.modifiers, cx);
        }
    }

    pub fn on_mouse_up(&mut self, event: &MouseUpEvent, is_over: bool, cx: &mut Context<Self>) {
        if self.is_selecting && event.button == MouseButton::Left {
            self.is_selecting = false;
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            if let Some(text) = self.session.read(cx).selected_text() {
                cx.write_to_primary(ClipboardItem::new_string(text));
            }
            return;
        }
        let button = match event.button {
            MouseButton::Left => Button::Left,
            MouseButton::Middle => Button::Middle,
            MouseButton::Right => Button::Right,
            MouseButton::Navigate(_) => return,
        };
        if is_over {
            self.report(Mouse::Up(button), event.position, event.modifiers, cx);
        }
    }

    pub fn on_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        const LINES: f32 = 3.;
        let height = self.scroll.layout.get().cell.height;
        self.wheel += match event.delta {
            ScrollDelta::Lines(lines) => lines.y * LINES,
            _ => event.delta.pixel_delta(height).y / height,
        };
        let lines = self.wheel.trunc();
        self.wheel -= lines;
        let count = lines.abs() as usize;
        if count == 0 {
            return;
        }
        let wheel = match lines > 0. {
            true => Mouse::WheelUp,
            false => Mouse::WheelDown,
        };
        if self.report(wheel, event.position, event.modifiers, cx) {
            // Once was enough to find out that it wants them.
            for _ in 1..count.div_ceil(LINES as usize) {
                self.report(wheel, event.position, event.modifiers, cx);
            }
            return;
        }
        self.session.update(cx, |session, cx| {
            let mode = session.mode();
            if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
                let key = match (lines > 0., mode.contains(TermMode::APP_CURSOR)) {
                    (true, true) => "\x1bOA",
                    (true, false) => "\x1b[A",
                    (false, true) => "\x1bOB",
                    (false, false) => "\x1b[B",
                };
                session.report(key.repeat(count).into_bytes());
            } else {
                session.scroll(Scroll::Delta(lines as i32), cx);
            }
        });
    }

    /// Addresses can be opened while the same key is held as in editors.
    pub fn find_link(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let at = self.pointer.filter(|_| modifiers.secondary(cx));
        let link = at.and_then(|at| {
            let (place, _, _) = self.place(at, cx);
            let (uri, start, end) = self.session.read(cx).link_at(place)?;
            Some(Link { uri, start, end })
        });
        if link != self.link {
            self.link = link;
            cx.notify();
        }
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Text that is typed or composed. There is nothing to edit in a terminal, so
/// there is never any text before the cursor.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, cx: &mut Context<Self>) -> Option<Range<usize>> {
        let composing = &self.session.read(cx).composing;
        (!composing.is_empty()).then(|| 0..composing.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, |session, cx| {
            session.composing.clear();
            cx.notify();
        });
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.update(cx, |session, cx| {
            session.composing.clear();
            if !text.is_empty() {
                session.type_bytes(text.replace('\n', "\r").into_bytes(), cx);
            }
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.update(cx, |session, cx| {
            session.composing = text.to_owned();
            cx.notify();
        });
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.scroll.layout.get();
        let cursor = self.session.read(cx).screen.lock().grid().cursor.point;
        let place = point(
            layout.cell.width * cursor.column.0 as f32,
            layout.cell.height * cursor.line.0 as f32,
        );
        Some(Bounds::new(layout.bounds.origin + place, layout.cell))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("terminal")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .p(PADDING)
            .rounded(ui::size(14.))
            .bg(cx.look().field)
            .child(ScreenElement(cx.entity()))
            .vertical_scrollbar(&self.scroll)
    }
}
