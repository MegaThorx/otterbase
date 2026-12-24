//! A diagram of tables that can be looked at, searched, and moved around in.
//! What it shows and what its menus do is up to whoever uses it.

mod paint;

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        spinner::Spinner,
        tab::{Tab, TabBar},
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::ObjectName,
    diagram::{
        self, COLORS, Camera, Colors, Detail, Drawing, Graph, Letters, Link, Look, NAME_SIZE, Rect,
        Size,
    },
};

use crate::{registry::FixedKeys, ui};
use paint::Marks;

const CONTEXT: &str = "Diagram";

/// Around a diagram and the bar above it.
pub const TAB: &str = "DiagramTab";

/// Keys that work in every diagram.
pub const KEYS: &[FixedKeys] = &[
    keys("Go to the next table", &["left", "right", "up", "down"]),
    keys(
        "Move the selected tables",
        &["alt-left", "alt-right", "alt-up", "alt-down"],
    ),
    keys("Open the selected table", &["enter"]),
    keys("Take the selection out of the diagram", &["delete"]),
    keys("Select all tables", &["secondary-a"]),
    keys("Zoom", &["+", "-"]),
    keys("Show the whole diagram", &["0"]),
];

const fn keys(title: &'static str, keys: &'static [&'static str]) -> FixedKeys {
    FixedKeys {
        title,
        keys,
        context: CONTEXT,
    }
}

/// The names of the colors in [`ui::series_color`].
const COLOR_NAMES: [&str; COLORS] = [
    "Blue", "Orange", "Teal", "Yellow", "Pink", "Green", "Purple", "Red",
];

/// Movements below this are a click.
const STILL: f32 = 4.;
/// So close to the edge of a table a new relation starts.
const PORT: f32 = 9.;
const MOST: f32 = 4.;
const MAP: (f32, f32) = (190., 130.);

pub enum DiagramEvent {
    /// The look is different, and worth keeping.
    Changed,
    /// A table was double-clicked.
    Open(ObjectName),
    /// The user drew a line from a column to another one, or to a table.
    Draw {
        from: (ObjectName, String),
        to: (ObjectName, Option<String>),
    },
    /// The user wants these out of the diagram.
    Remove(Vec<ObjectName>),
    RemoveLink(Link),
}

/// What a menu is about.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Nothing,
    /// The table under the pointer, and all that are selected.
    Tables(ObjectName, Vec<ObjectName>),
    Link(Link),
}

type Menu = Rc<dyn Fn(&Target, PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// What a pressed button does.
enum Press {
    Pan,
    Move(Vec<usize>),
    Frame(diagram::Point),
    Draw(usize, usize),
}

struct Pressed {
    what: Press,
    start: Point<Pixels>,
    last: Point<Pixels>,
    has_moved: bool,
}

pub struct DiagramView {
    drawing: Arc<Drawing>,
    /// Whether the drawing was made at least once.
    is_drawn: bool,
    look: Look,
    letters: Option<Arc<Letters>>,
    selected: BTreeSet<ObjectName>,
    /// A line that is selected, instead of tables.
    link: Option<Link>,
    hover: Hover,
    search: Entity<InputState>,
    found: Vec<usize>,
    /// Which one of those is in the middle.
    current: usize,
    pressed: Option<Pressed>,
    pointer: Option<Point<Pixels>>,
    bounds: Rc<RefCell<Bounds<Pixels>>>,
    /// Lays out the tables, or finds better ways for the lines.
    work: Option<Task<()>>,
    /// To be brought into the middle once there is a drawing.
    wanted: Option<ObjectName>,
    menu: Menu,
    /// Whether relations can be drawn.
    can_draw: bool,
    focus: FocusHandle,
    _search: Subscription,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Hover {
    table: Option<usize>,
    column: Option<usize>,
    /// Whether the pointer is where a new relation starts.
    is_port: bool,
    link: Option<usize>,
}

impl EventEmitter<DiagramEvent> for DiagramView {}

impl DiagramView {
    pub fn new(look: Look, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a table"));
        let changes = cx.subscribe(&search, |this, _, event, cx| match event {
            InputEvent::Change => this.find(cx),
            InputEvent::PressEnter { .. } => this.find_next(cx),
            _ => {}
        });
        Self {
            drawing: Arc::default(),
            is_drawn: false,
            look,
            letters: None,
            selected: BTreeSet::new(),
            link: None,
            hover: Hover::default(),
            search,
            found: Vec::new(),
            current: 0,
            pressed: None,
            pointer: None,
            bounds: Rc::default(),
            work: None,
            wanted: None,
            menu: Rc::new(|_, menu, _, _| menu),
            can_draw: false,
            focus: cx.focus_handle(),
            _search: changes,
        }
    }

    /// What the menus have besides colors and the like.
    pub fn menu(
        mut self,
        menu: impl Fn(&Target, PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        self.menu = Rc::new(menu);
        self
    }

    /// Lets the user draw relations from one column to another.
    pub fn drawable(mut self) -> Self {
        self.can_draw = true;
        self
    }

    pub fn look(&self) -> &Look {
        &self.look
    }

    /// Shows another state as a whole, such as an earlier one. What is in view
    /// stays in view.
    pub fn show_state(&mut self, graph: Graph, mut look: Look, cx: &mut Context<Self>) {
        look.camera = self.look.camera;
        let is_same = look == self.look && graph == self.drawing.graph && self.is_drawn;
        self.look = look;
        if !is_same {
            self.draw_again(graph, cx);
        }
    }

    /// A table is about to be shown under another name.
    pub fn rename(&mut self, old: &ObjectName, new: &ObjectName) {
        if self.selected.remove(old) {
            self.selected.insert(new.clone());
        }
    }

    pub fn drawing(&self) -> &Arc<Drawing> {
        &self.drawing
    }

    pub fn graph(&self) -> &Graph {
        &self.drawing.graph
    }

    /// Whether there is something to look at.
    pub fn is_drawn(&self) -> bool {
        self.is_drawn
    }

    /// Whether everything is in its place.
    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.is_drawn && self.work.is_none()
    }

    /// Shows these tables. Those that were there already stay where they are.
    pub fn set_graph(&mut self, graph: Graph, cx: &mut Context<Self>) {
        self.look.carry_over(&self.drawing.graph, &graph);
        self.draw_again(graph, cx);
    }

    fn draw_again(&mut self, graph: Graph, cx: &mut Context<Self>) {
        let letters = self.letters(cx);
        let (detail, spots) = (self.look.detail, self.look.spots().clone());
        let made =
            cx.background_spawn(async move { Drawing::new(graph, detail, &letters, &spots) });
        // A table on its way would be somewhere else afterwards.
        self.pressed = None;
        self.work = Some(cx.spawn(async move |this, cx| {
            let drawing = made.await;
            let _ = this.update(cx, |this, cx| this.show(drawing, cx));
        }));
        cx.notify();
    }

    fn show(&mut self, drawing: Drawing, cx: &mut Context<Self>) {
        self.work = None;
        let is_other = self.drawing.detail != drawing.detail;
        let spots = drawing.spots();
        let known = self.look.spots();
        let is_new = spots
            .iter()
            .any(|(table, spot)| known.get(table) != Some(spot));
        self.look.spots_mut().extend(spots);
        let old = std::mem::replace(&mut self.drawing, Arc::new(drawing));
        let graph = &self.drawing.graph;
        self.selected
            .retain(|table| graph.place_of(table).is_some());
        self.link = self.link.take().filter(|link| graph.links.contains(link));
        self.hover = Hover::default();
        self.is_drawn = true;
        // The same tables stay in view when others sizes put them elsewhere.
        if is_other
            && let Some(camera) = self.look.camera
            && let Some(ix) = middle_table(&old, camera)
            && let Some(ix) = self.drawing.graph.place_of(&old.graph.tables[ix].name)
        {
            let center = self.drawing.cards[ix].rect.middle();
            self.look.camera = Some(Camera { center, ..camera });
        }
        self.find_again(cx);
        if let Some(table) = self.wanted.take() {
            self.reveal(&table, cx);
        }
        if is_new {
            cx.emit(DiagramEvent::Changed);
        }
        cx.notify();
    }

    fn letters(&mut self, cx: &App) -> Arc<Letters> {
        self.letters
            .get_or_insert_with(|| Arc::new(letters(cx)))
            .clone()
    }

    pub fn set_detail(&mut self, detail: Detail, cx: &mut Context<Self>) {
        if self.look.detail != detail {
            self.look.detail = detail;
            self.draw_again(self.drawing.graph.clone(), cx);
            cx.emit(DiagramEvent::Changed);
        }
    }

    /// Finds new places for all tables.
    pub fn arrange(&mut self, cx: &mut Context<Self>) {
        self.look.forget_spots(None);
        self.look.camera = None;
        self.draw_again(self.drawing.graph.clone(), cx);
        cx.emit(DiagramEvent::Changed);
    }

    fn screen(&self) -> Size {
        let size = self.bounds.borrow().size;
        Size {
            width: size.width.into(),
            height: size.height.into(),
        }
    }

    fn camera(&self) -> Camera {
        self.look.camera.unwrap_or_else(|| {
            let all = self.drawing.bounds().unwrap_or_default();
            Camera::fit(all, self.screen(), 1.)
        })
    }

    pub fn fit(&mut self, cx: &mut Context<Self>) {
        self.look.camera = None;
        cx.emit(DiagramEvent::Changed);
        cx.notify();
    }

    /// Makes it larger or smaller around a place, or around the middle.
    pub fn zoom(&mut self, by: f32, at: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let at = at.map_or(diagram::Point::default(), |at| self.off_middle(at));
        let camera = self.camera();
        let all = self.drawing.bounds().unwrap_or_default();
        let least = Camera::fit(all, self.screen(), 1.).scale * 0.5;
        self.set_camera(camera.zoomed(by, at, least.min(camera.scale), MOST), cx);
    }

    fn shift(&mut self, by: Point<Pixels>, cx: &mut Context<Self>) {
        self.set_camera(self.camera().moved(by.x.into(), by.y.into()), cx);
    }

    fn set_camera(&mut self, mut camera: Camera, cx: &mut Context<Self>) {
        // Not so far that nothing is left to find the way back.
        if let Some(all) = self.drawing.bounds() {
            camera.center.x = camera.center.x.clamp(all.x, all.right());
            camera.center.y = camera.center.y.clamp(all.y, all.bottom());
        }
        self.look.camera = Some(camera);
        cx.emit(DiagramEvent::Changed);
        cx.notify();
    }

    fn off_middle(&self, position: Point<Pixels>) -> diagram::Point {
        let from = position - self.bounds.borrow().center();
        diagram::Point::new(from.x.into(), from.y.into())
    }

    fn place(&self, position: Point<Pixels>) -> diagram::Point {
        self.camera().to_drawing(self.off_middle(position))
    }

    fn at(&self, position: Point<Pixels>) -> Hover {
        let (at, scale) = (self.place(position), self.camera().scale);
        let near = PORT / scale.max(0.5);
        // The circles at the edge are half outside.
        // Those that are selected lie on top.
        let mut selected = self.selected_places().into_iter().rev();
        let on_top = selected.find(|ix| self.drawing.cards[*ix].rect.has(at));
        let table = on_top.or_else(|| self.drawing.table_at(at)).or_else(|| {
            let mut cards = self.drawing.cards.iter();
            cards.rposition(|card| {
                let rect = card.rect;
                self.can_draw && (rect.y..rect.bottom()).contains(&at.y) && {
                    let out = (rect.x - at.x).max(at.x - rect.right());
                    out > 0. && out < near / 2.
                }
            })
        });
        let Some(ix) = table else {
            return Hover {
                link: self.drawing.link_at(at, 5. / scale),
                ..Hover::default()
            };
        };
        let rect = self.drawing.cards[ix].rect;
        // Only where rows can be read.
        let column = self
            .drawing
            .column_at(ix, at.y)
            .filter(|_| self.can_draw && scale > 0.42);
        let is_port = (at.x - rect.x).abs().min((rect.right() - at.x).abs()) < near;
        Hover {
            table,
            column,
            is_port: is_port && column.is_some(),
            link: None,
        }
    }

    fn name(&self, table: usize) -> ObjectName {
        self.drawing.graph.tables[table].name.clone()
    }

    pub fn selected(&self) -> &BTreeSet<ObjectName> {
        &self.selected
    }

    /// Selects a table and brings it into the middle.
    pub fn reveal(&mut self, table: &ObjectName, cx: &mut Context<Self>) {
        let Some(ix) = self.drawing.graph.place_of(table) else {
            self.wanted = Some(table.clone());
            self.selected = BTreeSet::from([table.clone()]);
            return;
        };
        self.link = None;
        self.selected = BTreeSet::from([table.clone()]);
        self.center(ix, cx);
    }

    fn center(&mut self, table: usize, cx: &mut Context<Self>) {
        let camera = Camera {
            center: self.drawing.cards[table].rect.middle(),
            // Large enough to read it.
            scale: self.camera().scale.max(0.75),
        };
        self.set_camera(camera, cx);
    }

    /// Scrolls only if it isn't on the screen entirely.
    fn bring_into_view(&mut self, table: usize, cx: &mut Context<Self>) {
        let rect = self.drawing.cards[table].rect;
        let seen = self.camera().seen(self.screen());
        let is_inside = seen.x <= rect.x
            && seen.y <= rect.y
            && seen.right() >= rect.right()
            && seen.bottom() >= rect.bottom();
        if !is_inside {
            let center = rect.middle();
            self.set_camera(
                Camera {
                    center,
                    ..self.camera()
                },
                cx,
            );
        }
    }

    fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let adds = event.modifiers.shift || event.modifiers.secondary(cx);
        let hover = self.at(event.position);
        let what = match (event.button, hover) {
            (MouseButton::Middle, _) => Press::Pan,
            (
                _,
                Hover {
                    table: None, link, ..
                },
            ) => {
                self.link = link.map(|ix| self.drawing.graph.links[ix].clone());
                if !adds {
                    self.selected.clear();
                }
                match adds {
                    true => Press::Frame(self.place(event.position)),
                    false => Press::Pan,
                }
            }
            (
                _,
                Hover {
                    table: Some(table),
                    column: Some(column),
                    is_port: true,
                    ..
                },
            ) => Press::Draw(table, column),
            (
                _,
                Hover {
                    table: Some(table), ..
                },
            ) => {
                let name = self.name(table);
                self.link = None;
                if event.click_count == 2 {
                    self.pressed = None;
                    cx.emit(DiagramEvent::Open(name));
                    return;
                }
                match (adds, self.selected.contains(&name)) {
                    (true, true) => drop(self.selected.remove(&name)),
                    (true, false) => drop(self.selected.insert(name)),
                    // Several can be moved at once.
                    (false, true) => {}
                    (false, false) => self.selected = BTreeSet::from([name]),
                }
                Press::Move(self.selected_places())
            }
        };
        self.pressed = Some(Pressed {
            what,
            start: event.position,
            last: event.position,
            has_moved: false,
        });
        cx.notify();
    }

    fn selected_places(&self) -> Vec<usize> {
        let graph = &self.drawing.graph;
        self.selected
            .iter()
            .filter_map(|table| graph.place_of(table))
            .collect()
    }

    fn moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.pointer = Some(event.position);
        if event.pressed_button.is_none() && self.pressed.is_some() {
            // It was let go outside of the window.
            self.release(cx);
        }
        let Some(pressed) = &mut self.pressed else {
            let hover = self.at(event.position);
            if hover != self.hover {
                self.hover = hover;
                cx.notify();
            }
            return;
        };
        let far = event.position - pressed.start;
        pressed.has_moved |= f32::from(far.x).hypot(f32::from(far.y)) > STILL;
        if !pressed.has_moved {
            return;
        }
        let step = event.position - pressed.last;
        pressed.last = event.position;
        match &pressed.what {
            Press::Pan => self.shift(step, cx),
            Press::Move(tables) => {
                let (tables, scale) = (tables.clone(), self.camera().scale);
                let (x, y) = (f32::from(step.x) / scale, f32::from(step.y) / scale);
                self.move_tables(&tables, x, y);
            }
            Press::Draw(..) => self.hover = self.at(event.position),
            Press::Frame(_) => {}
        }
        cx.notify();
    }

    /// Moves what is selected as the pointer does, until it is put down.
    pub fn move_selected(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        self.move_tables(&self.selected_places(), x, y);
        cx.notify();
    }

    fn move_tables(&mut self, tables: &[usize], x: f32, y: f32) {
        // The others must not move only to keep everything in view.
        self.look.camera = Some(self.camera());
        // The place at the time counts, not that of a layout still going on.
        self.work = None;
        let drawing = Arc::make_mut(&mut self.drawing);
        let mut links = BTreeSet::new();
        for table in tables {
            let rect = &mut drawing.cards[*table].rect;
            (rect.x, rect.y) = (rect.x + x, rect.y + y);
            links.extend(drawing.links_of(*table));
        }
        drawing.reroute(&links.into_iter().collect::<Vec<_>>());
    }

    /// Keeps where these tables are now, and leads the lines well again.
    fn put_down(&mut self, tables: &[usize], cx: &mut Context<Self>) {
        for table in tables {
            let rect = &mut Arc::make_mut(&mut self.drawing).cards[*table].rect;
            (rect.x, rect.y) = (rect.x.round(), rect.y.round());
            let spot = diagram::Point::new(rect.x, rect.y);
            let name = self.name(*table);
            self.look.spots_mut().insert(name, spot);
        }
        cx.emit(DiagramEvent::Changed);
        self.draw_again(self.drawing.graph.clone(), cx);
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        let Some(pressed) = self.pressed.take() else {
            return;
        };
        cx.notify();
        if !pressed.has_moved {
            return;
        }
        match pressed.what {
            Press::Pan => {}
            Press::Move(tables) => self.put_down(&tables, cx),
            Press::Frame(from) => {
                let frame = Rect::between(from, self.place(pressed.last));
                let cards = self.drawing.cards.iter().enumerate();
                let inside = cards.filter(|(_, card)| card.rect.overlaps(&frame));
                let inside: Vec<ObjectName> = inside.map(|(ix, _)| self.name(ix)).collect();
                self.selected.extend(inside);
            }
            Press::Draw(table, column) => {
                let to = self.at(pressed.last);
                let Some(other) = to.table else {
                    return;
                };
                let name = |table: usize, column: usize| {
                    self.drawing.graph.tables[table].columns[column]
                        .name
                        .clone()
                };
                if (table, Some(column)) != (other, to.column) {
                    cx.emit(DiagramEvent::Draw {
                        from: (self.name(table), name(table, column)),
                        to: (
                            self.name(other),
                            to.column.map(|column| name(other, column)),
                        ),
                    });
                }
            }
        }
    }

    fn target(&self) -> Target {
        if let Some(link) = &self.link {
            return Target::Link(link.clone());
        }
        let selected: Vec<ObjectName> = self.selected.iter().cloned().collect();
        let hover = self.hover.table.map(|ix| self.name(ix));
        let first = hover.filter(|table| self.selected.contains(table));
        match first.or_else(|| selected.first().cloned()) {
            Some(first) => Target::Tables(first, selected),
            None => Target::Nothing,
        }
    }

    pub fn set_color(&mut self, color: Option<usize>, cx: &mut Context<Self>) {
        for table in &self.selected {
            match color {
                Some(color) => drop(self.look.colors.insert(table.clone(), color)),
                None => drop(self.look.colors.remove(table)),
            }
        }
        cx.emit(DiagramEvent::Changed);
        cx.notify();
    }

    /// The colors the user gave, or one for each schema if there are several.
    fn colors(&self) -> Vec<Option<usize>> {
        let tables = &self.drawing.graph.tables;
        let schemas: BTreeSet<&str> = tables.iter().map(|t| t.name.schema.as_str()).collect();
        let schemas: BTreeMap<&str, usize> = match schemas.len() {
            0 | 1 => BTreeMap::new(),
            _ => schemas
                .into_iter()
                .enumerate()
                .map(|(ix, name)| (name, ix))
                .collect(),
        };
        let color = |table: &diagram::Table| {
            let own = self.look.colors.get(&table.name).copied();
            own.or_else(|| Some(schemas.get(table.name.schema.as_str())? % COLORS))
        };
        tables.iter().map(color).collect()
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        self.current = 0;
        self.find_again(cx);
        if let Some(ix) = self.found.first() {
            self.center(*ix, cx);
        }
        cx.notify();
    }

    fn find_again(&mut self, cx: &App) {
        let text = self.search.read(cx).value().trim().to_lowercase();
        self.found.clear();
        if text.is_empty() {
            return;
        }
        let tables = self.drawing.graph.tables.iter().enumerate();
        let mut found: Vec<(u8, usize)> = tables
            .filter_map(|(ix, table)| {
                let name = table.name.name.to_lowercase();
                let rank = match name.find(&text) {
                    Some(0) if name.len() == text.len() => 0,
                    Some(0) => 1,
                    Some(_) => 2,
                    None if table.name.to_string().to_lowercase().contains(&text) => 3,
                    None => {
                        let mut columns = table.columns.iter();
                        columns.find(|column| column.name.to_lowercase().contains(&text))?;
                        4
                    }
                };
                Some((rank, ix))
            })
            .collect();
        found.sort_unstable();
        self.found = found.into_iter().map(|(_, ix)| ix).collect();
        self.current = self.current.min(self.found.len().saturating_sub(1));
    }

    fn find_next(&mut self, cx: &mut Context<Self>) {
        if self.found.is_empty() {
            return;
        }
        // The first Enter selects the one that is in the middle already.
        let is_selected = self.selected.contains(&self.name(self.found[self.current]));
        if is_selected {
            self.current = (self.current + 1) % self.found.len();
        }
        let table = self.name(self.found[self.current]);
        self.reveal(&table, cx);
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| {
            search.focus(window, cx);
            let end = search.value().len();
            search.set_selected_range(0..end, cx);
        });
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The keys belong to the search while somebody types there.
        if !self.focus.is_focused(window) {
            if event.keystroke.key == "escape" {
                self.focus.focus(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let modifiers = &event.keystroke.modifiers;
        let step = match event.keystroke.key.as_str() {
            "left" => Some((-1., 0.)),
            "right" => Some((1., 0.)),
            "up" => Some((0., -1.)),
            "down" => Some((0., 1.)),
            _ => None,
        };
        if modifiers.secondary(cx) && event.keystroke.key == "a" {
            let tables = &self.drawing.graph.tables;
            self.selected = tables.iter().map(|table| table.name.clone()).collect();
            self.link = None;
        } else if modifiers.control || modifiers.platform {
            return;
        } else if let Some((x, y)) = step {
            match modifiers.alt {
                true => {
                    let tables = self.selected_places();
                    self.move_selected(x * 20., y * 20., cx);
                    self.put_down(&tables, cx);
                }
                false => self.go(x, y, cx),
            }
        } else {
            match event.keystroke.key.as_str() {
                "+" | "=" => self.zoom(1.25, None, cx),
                "-" => self.zoom(0.8, None, cx),
                "0" => self.fit(cx),
                "escape" => {
                    self.pressed = None;
                    self.selected.clear();
                    self.link = None;
                }
                "enter" => match self.target() {
                    Target::Tables(table, _) => cx.emit(DiagramEvent::Open(table)),
                    _ => return,
                },
                "delete" | "backspace" => match self.target() {
                    Target::Tables(_, tables) => cx.emit(DiagramEvent::Remove(tables)),
                    Target::Link(link) => cx.emit(DiagramEvent::RemoveLink(link)),
                    Target::Nothing => return,
                },
                _ => return,
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Selects the closest table in a direction.
    fn go(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let cards = &self.drawing.cards;
        let from = self.selected_places().first().copied();
        let start = match from {
            Some(ix) => cards[ix].rect.middle(),
            None => self.camera().center,
        };
        let others = cards.iter().enumerate().filter(|(ix, _)| Some(*ix) != from);
        let far = others.filter_map(|(ix, card)| {
            let to = card.rect.middle();
            let (across, down) = (to.x - start.x, to.y - start.y);
            let ahead = across * x + down * y;
            let aside = (across * y).abs() + (down * x).abs();
            let is_there = from.is_none() || (ahead > 1. && ahead * 2. > aside);
            is_there.then_some((ahead.abs() + aside * 2., ix))
        });
        if let Some((_, ix)) = far.min_by(|a, b| a.0.total_cmp(&b.0)) {
            self.link = None;
            self.selected = BTreeSet::from([self.name(ix)]);
            self.bring_into_view(ix, cx);
        }
    }

    fn marks(&self) -> Marks {
        let link = self.link.as_ref();
        let link = link.and_then(|link| self.drawing.graph.links.iter().position(|l| l == link));
        let (mut draft, mut frame) = (None, None);
        if let Some(pressed) = self.pressed.as_ref().filter(|pressed| pressed.has_moved) {
            let to = self.place(pressed.last);
            match pressed.what {
                Press::Draw(table, column) => {
                    let name = &self.drawing.graph.tables[table].columns[column].name;
                    let rect = self.drawing.cards[table].rect;
                    let x = if to.x < rect.middle().x {
                        rect.x
                    } else {
                        rect.right()
                    };
                    let y = self.drawing.height_of(table, Some(name));
                    draft = Some((diagram::Point::new(x, y), to));
                }
                Press::Frame(from) => frame = Some(Rect::between(from, to)),
                Press::Pan | Press::Move(_) => {}
            }
        }
        Marks {
            selected: self.selected_places().into_iter().collect(),
            link,
            hover: self.hover.table,
            column: self.hover.table.zip(self.hover.column),
            hover_link: self.hover.link,
            found: self.found.iter().copied().collect(),
            draft,
            frame,
            colors: self.colors(),
        }
    }

    /// What a file of it looks like, with the colors on the screen.
    pub fn file_colors(&self, cx: &App) -> Colors {
        let theme = cx.theme();
        let hex = |color: Hsla| {
            let color = Rgba::from(theme.background.blend(color));
            let part = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
            format!(
                "#{:02x}{:02x}{:02x}",
                part(color.r),
                part(color.g),
                part(color.b)
            )
        };
        let heads = self.colors().into_iter();
        Colors {
            background: hex(theme.background),
            card: hex(paint::card_color(cx)),
            head: hex(paint::head_color(None, cx)),
            border: hex(paint::border_color(cx)),
            text: hex(theme.foreground),
            muted: hex(theme.muted_foreground),
            key: hex(theme.yellow),
            line: hex(paint::line_color(cx)),
            virtual_line: hex(paint::virtual_color(cx)),
            heads: heads
                .map(|series| series.map(|_| hex(paint::head_color(series, cx))))
                .collect(),
        }
    }
}

/// The table closest to the middle of the screen.
fn middle_table(drawing: &Drawing, camera: Camera) -> Option<usize> {
    let far = drawing.cards.iter().map(|card| {
        let middle = card.rect.middle();
        (middle.x - camera.center.x).hypot(middle.y - camera.center.y)
    });
    let far = far.enumerate().min_by(|a, b| a.1.total_cmp(&b.1));
    far.map(|(ix, _)| ix)
}

/// Measures the letters of the interface's font once.
fn letters(cx: &App) -> Letters {
    let text_system = cx.text_system();
    let normal = font(cx.theme().font_family.clone());
    let mut bold = normal.clone();
    bold.weight = FontWeight::SEMIBOLD;
    let usual = Letters::default();
    let widths = |font: &Font, usual: &[f32]| -> Vec<f32> {
        let font = text_system.resolve_font(font);
        // At a large size, as some systems round.
        let letters = (' '..='~').zip(usual);
        letters
            .map(|(letter, usual)| {
                let width = text_system.advance(font, px(100.), letter);
                width.map_or(*usual, |width| f32::from(width.width) / 100.)
            })
            .collect()
    };
    Letters {
        widths: widths(&normal, &usual.widths),
        bold: widths(&bold, &usual.bold),
        other: usual.other,
    }
}

// How it looks.
impl DiagramView {
    /// How much is shown, the search, and how large it is. For a toolbar.
    pub fn controls(&self, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let details = [
            (Detail::Columns, "Columns"),
            (Detail::Keys, "Keys"),
            (Detail::Names, "Names"),
        ];
        let now = details
            .iter()
            .position(|(detail, _)| *detail == self.look.detail);
        let detail = TabBar::new("detail")
            .segmented()
            .small()
            .selected_index(now.unwrap_or_default())
            .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                this.set_detail(details[*ix].0, cx);
            }))
            .children(details.map(|(_, name)| Tab::new().label(name)));
        let is_searching = !self.search.read(cx).value().trim().is_empty();
        let count = match self.found.len() {
            0 => "none".to_owned(),
            all => format!("{} of {all}", self.current + 1),
        };
        let search = h_flex()
            .gap_2()
            .child(
                div().w(px(200.)).child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).xsmall()),
                ),
            )
            .when(is_searching, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(count),
                )
            });
        let button = |id: &'static str, icon: IconName, tip: &'static str| {
            Button::new(id)
                .icon(icon)
                .small()
                .ghost()
                .tooltip(tip)
                .accessibility_label(tip)
        };
        let percent = format!("{:.0}%", self.camera().scale * 100.);
        let size = h_flex()
            .gap_0p5()
            .when(self.work.is_some(), |this| {
                this.child(Spinner::new().small()).child(div().w_1())
            })
            .child(
                button("zoom-out", IconName::ZoomOut, "Zoom out")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(0.8, None, cx))),
            )
            .child(
                Button::new("full-size")
                    .label(percent)
                    .small()
                    .ghost()
                    .w(px(52.))
                    .tooltip("Back to 100%")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let scale = this.camera().scale;
                        this.zoom(1. / scale, None, cx);
                    })),
            )
            .child(
                button("zoom-in", IconName::ZoomIn, "Zoom in")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(1.25, None, cx))),
            )
            .child(
                button("fit", IconName::Maximize, "Show the whole diagram")
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx))),
            )
            .child(
                button("arrange", IconName::Network, "Arrange all tables again")
                    .on_click(cx.listener(|this, _, window, cx| this.ask_to_arrange(window, cx))),
            );
        [
            detail.into_any_element(),
            search.into_any_element(),
            size.into_any_element(),
        ]
    }

    /// Where the user has put tables is lost.
    pub fn ask_to_arrange(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::WindowExt as _;
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let this = this.clone();
            dialog
                .title("Arrange all tables again?")
                .description("Tables that you moved go somewhere else.")
                .ok_text("Arrange")
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.arrange(cx));
                    true
                })
        });
    }

    fn map(&self, marks: &Marks, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (all, screen) = (self.drawing.bounds()?, self.screen());
        let seen = self.camera().seen(screen);
        let sees_all = seen.x <= all.x
            && seen.y <= all.y
            && seen.right() >= all.right()
            && seen.bottom() >= all.bottom();
        if sees_all || screen.width < MAP.0 * 2.5 || screen.height < MAP.1 * 2.5 {
            return None;
        }
        let theme = cx.theme();
        let (drawing, camera, marks) = (self.drawing.clone(), self.camera(), marks.clone());
        let place = Rc::new(RefCell::new(Bounds::default()));
        let painted = place.clone();
        let look_at = move |this: &mut Self, at: Point<Pixels>, cx: &mut Context<Self>| {
            let bounds: Bounds<Pixels> = *place.borrow();
            let small = Size {
                width: bounds.size.width.into(),
                height: bounds.size.height.into(),
            };
            let from = at - bounds.center();
            let at = diagram::Point::new(from.x.into(), from.y.into());
            let center = paint::map_camera(all, small).to_drawing(at);
            this.set_camera(
                Camera {
                    center,
                    ..this.camera()
                },
                cx,
            );
        };
        let look_at = Rc::new(look_at);
        let drag = look_at.clone();
        Some(
            div()
                .id("map")
                .absolute()
                .right_3()
                .bottom_3()
                .w(px(MAP.0))
                .h(px(MAP.1))
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover.opacity(0.94))
                .shadow_sm()
                .overflow_hidden()
                .occlude()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        look_at(this, event.position, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    if event.pressed_button == Some(MouseButton::Left) && this.pressed.is_none() {
                        drag(this, event.position, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    canvas(
                        move |bounds, _, _| *painted.borrow_mut() = bounds,
                        move |bounds, (), window, cx| {
                            paint::paint_map(&drawing, camera, screen, &marks, bounds, window, cx);
                        },
                    )
                    .size_full(),
                ),
        )
    }

    fn tooltip(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        if self.pressed.is_some() {
            return None;
        }
        let theme = cx.theme();
        let pointer = self.pointer?;
        let graph = &self.drawing.graph;
        let mut lines: Vec<(SharedString, bool)> = Vec::new();
        if let Some(ix) = self.hover.link {
            let link = &graph.links[ix];
            let side = |table: usize, columns: &[String]| {
                format!("{} ({})", graph.tables[table].name.name, columns.join(", "))
            };
            let (from, to) = (
                side(link.from, &link.columns),
                side(link.to, &link.referenced_columns),
            );
            lines.push((link.name.clone().into(), true));
            lines.push((format!("{from} refers to {to}").into(), false));
            if link.is_virtual {
                lines.push(("The database doesn't know this one.".into(), false));
            }
        } else {
            let (ix, card) = self.hover.table.map(|ix| (ix, &self.drawing.cards[ix]))?;
            let table = &graph.tables[ix];
            let is_small = self.camera().scale * NAME_SIZE < 9.;
            let is_cut = card.name.text.ends_with('…');
            if is_small || is_cut || table.comment.is_some() {
                lines.push((table.name.to_string().into(), true));
            }
            lines.extend(table.comment.clone().map(|text| (text.into(), false)));
            let row = self
                .hover
                .column
                .and_then(|column| card.rows.iter().find(|row| row.column == column));
            if let Some(row) = row
                && (row.name.text.ends_with('…') || row.type_name.text.ends_with('…'))
            {
                let column = &table.columns[row.column];
                lines.push((
                    format!("{} {}", column.name, column.type_name).into(),
                    false,
                ));
            }
        }
        if lines.is_empty() {
            return None;
        }
        let bounds = *self.bounds.borrow();
        let at = pointer - bounds.origin;
        let is_right = at.x > bounds.size.width / 2.;
        let is_low = at.y > bounds.size.height / 2.;
        let lines = lines.into_iter().map(|(text, is_title)| {
            div()
                .when(is_title, |this| this.font_weight(FontWeight::MEDIUM))
                .when(!is_title, |this| this.text_color(theme.muted_foreground))
                .child(text)
        });
        Some(
            div()
                .absolute()
                .map(|this| match is_right {
                    true => this.right(bounds.size.width - at.x + px(14.)),
                    false => this.left(at.x + px(14.)),
                })
                .map(|this| match is_low {
                    true => this.bottom(bounds.size.height - at.y + px(6.)),
                    false => this.top(at.y + px(14.)),
                })
                .max_w(px(360.))
                .px_2p5()
                .py_1p5()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_md()
                .text_xs()
                .text_color(theme.popover_foreground)
                .children(lines),
        )
    }

    fn canvas(&self, marks: Marks) -> impl IntoElement + use<> {
        let size = self.bounds.clone();
        let (drawing, camera) = (self.drawing.clone(), self.camera());
        canvas(
            move |bounds, window, _| {
                if *size.borrow() != bounds {
                    *size.borrow_mut() = bounds;
                    // What is shown depends on it.
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            move |bounds, (), window, cx| {
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    paint::paint(&drawing, camera, &marks, bounds, window, cx);
                });
            },
        )
        .absolute()
        .size_full()
    }
}

/// Colors for the selected tables.
fn color_menu(view: &WeakEntity<DiagramView>, menu: PopupMenu, cx: &App) -> PopupMenu {
    let item = |name: &'static str, color: Option<usize>, cx: &App| {
        let view = view.clone();
        let shown = color.map(|color| ui::series_color(color, cx));
        PopupMenuItem::element(move |_, cx| {
            let border = cx.theme().border;
            h_flex()
                .gap_2()
                .child(div().size_3().rounded_xs().map(|this| match shown {
                    Some(color) => this.bg(color),
                    None => this.border_1().border_color(border),
                }))
                .child(name)
        })
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |view, cx| view.set_color(color, cx));
        })
    };
    let menu = menu.item(item("None", None, cx));
    let names = COLOR_NAMES.iter().enumerate();
    names.fold(menu, |menu, (ix, name)| menu.item(item(name, Some(ix), cx)))
}

impl Focusable for DiagramView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DiagramView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let marks = self.marks();
        let view = cx.weak_entity();
        let is_panning = matches!(
            &self.pressed,
            Some(Pressed {
                what: Press::Pan,
                has_moved: true,
                ..
            })
        );
        let cursor = match (is_panning, self.hover) {
            (true, _) => CursorStyle::ClosedHand,
            (_, Hover { is_port: true, .. }) => CursorStyle::Crosshair,
            (
                _,
                Hover {
                    table: None,
                    link: None,
                    ..
                },
            ) => CursorStyle::Arrow,
            _ => CursorStyle::PointingHand,
        };
        div()
            .id("diagram")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor(cursor)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::press))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.hover = this.at(event.position);
                    this.link = this
                        .hover
                        .link
                        .map(|ix| this.drawing.graph.links[ix].clone());
                    match this.hover.table.map(|ix| this.name(ix)) {
                        Some(table) if this.selected.contains(&table) => {}
                        table => this.selected = table.into_iter().collect(),
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event, _, cx| this.moved(event, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.release(cx)),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, _, _, cx| this.release(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.release(cx)),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let turned = event.delta.pixel_delta(px(40.));
                match event.modifiers.secondary(cx) || event.modifiers.control {
                    true => {
                        let by = (f32::from(turned.y) / 200.).exp2();
                        this.zoom(by, Some(event.position), cx);
                    }
                    false if event.modifiers.shift && turned.x == px(0.) => {
                        this.shift(point(turned.y, px(0.)), cx);
                    }
                    false => this.shift(turned, cx),
                }
                cx.stop_propagation();
            }))
            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                this.zoom(1. + event.delta, Some(event.position), cx);
            }))
            .on_hover(cx.listener(|this, is_inside: &bool, _, cx| {
                if !is_inside && this.pressed.is_none() {
                    (this.pointer, this.hover) = (None, Hover::default());
                    cx.notify();
                }
            }))
            .child(self.canvas(marks.clone()))
            .children(self.map(&marks, cx))
            .children(self.tooltip(cx))
            .context_menu(move |menu, window, cx| {
                let Ok((target, more)) =
                    view.update(cx, |this, _| (this.target(), this.menu.clone()))
                else {
                    return menu;
                };
                let height = window.viewport_size().height - px(40.);
                let menu = more(&target, menu.max_h(height), window, cx);
                let view = view.clone();
                match target {
                    Target::Tables(..) => {
                        menu.separator()
                            .submenu("Color", window, cx, move |menu, _, cx| {
                                color_menu(&view, menu, cx)
                            })
                    }
                    Target::Link(_) => menu,
                    Target::Nothing => menu
                        .item(PopupMenuItem::new("Show the whole diagram").on_click({
                            let view = view.clone();
                            move |_, _, cx| {
                                let _ = view.update(cx, |view, cx| view.fit(cx));
                            }
                        }))
                        .item(PopupMenuItem::new("Arrange all tables again").on_click(
                            move |_, window, cx| {
                                let _ = view.update(cx, |view, cx| view.ask_to_arrange(window, cx));
                            },
                        )),
                }
            })
    }
}
