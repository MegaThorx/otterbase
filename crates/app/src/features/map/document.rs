use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    assets::IconName,
    component::{
        Selectable as _, Sizable as _, h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::geo::{
    self, BORDERS_SOURCE, Bounds as Part, Camera, Colors, Geometry, Place, Point as Spot, Sketch,
};
use serde_json::json;
use uuid::Uuid;

use super::{
    draw::{self, CHOSEN_DOT, DOT, Key, Painting, Pen, Style},
    load::{self, Shapes},
    tiles::{self, HasLayer, Layer},
};
use crate::{
    features::{
        query::{QueryEditor, one_line},
        table_data::TableData,
    },
    registry::{Document, DocumentEvent, Saved},
    shell,
    state::State,
    ui::{
        self, ActiveLook as _, Letters as _, NoteKind, Scene,
        diagram::{Zoom, zoom_buttons},
        grid::{GridView, Model, RowId},
    },
};

pub const CONTEXT: &str = "Map";
pub const KEYS: &[(&str, &[&str])] = &[
    ("Move the map", &["left", "right", "up", "down"]),
    ("Zoom in or out", &["+", "-"]),
    ("Show all shapes", &["0"]),
    ("Select nothing", &["escape"]),
];

/// Rows can arrive in many small parts.
const SETTLE: Duration = Duration::from_millis(150);
/// Pixels that the pointer may be next to a shape.
const REACH: f64 = 4.;
/// A press that moves less than this is a click.
const STILL: f32 = 4.;
/// Values in the tooltip.
const MAX_VALUES: usize = 10;

/// The whole world in about one tile.
const WORLD: f64 = 256.;

pub fn connection_of(grid: &Entity<GridView>, cx: &App) -> Option<Uuid> {
    for editor in shell::all::<QueryEditor>(cx) {
        let editor = editor.read(cx);
        if editor.results.read(cx).grid == *grid {
            return editor.connection();
        }
    }
    let tables = shell::all::<TableData>(cx).into_iter();
    let mut tables = tables.map(|table| table.read(cx));
    let table = tables.find(|table| table.results.read(cx).grid == *grid)?;
    table.connection()
}

/// A tab with the shapes of the rows in a grid.
pub struct MapDocument {
    connection: Option<Uuid>,
    grid: Option<WeakEntity<GridView>>,
    /// The rows as they were when they were read last.
    seen: Option<Model>,
    /// By name, as the rows can come from another statement later.
    column: Option<SharedString>,
    color: Option<SharedString>,
    as_degrees: bool,
    shapes: Option<Arc<Shapes>>,
    /// Where each row is among the shapes.
    places: HashMap<RowId, usize>,
    colors: Arc<Colors>,
    sketch: Arc<Sketch>,
    world: Arc<Sketch>,
    camera: Option<Camera>,
    /// Where it is on the screen, known once it was drawn.
    bounds: Rc<RefCell<Bounds<Pixels>>>,
    painted: Rc<RefCell<Option<(Key, Painting)>>>,
    selected: HashSet<usize>,
    pointer: Option<Point<Pixels>>,
    hover: Option<usize>,
    /// Where the mouse went down, where it was last, and whether it moved.
    press: Option<(Point<Pixels>, Point<Pixels>, bool)>,
    layer: Layer,
    reading: Option<Task<()>>,
    coloring: Option<Task<()>>,
    sketching: Option<(f64, Task<()>)>,
    focus: FocusHandle,
    _watching: Vec<Subscription>,
}

impl EventEmitter<DocumentEvent> for MapDocument {}

impl HasLayer for MapDocument {
    fn layer(&mut self) -> &mut Layer {
        &mut self.layer
    }
}

impl Document for MapDocument {
    const KIND: &'static str = "map";

    fn open(saved: Saved, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = |name: &str| saved.state.get(name)?.as_str().map(SharedString::new);
        Self {
            connection: saved.connection,
            grid: None,
            seen: None,
            column: name("column"),
            color: name("color"),
            as_degrees: false,
            shapes: None,
            places: HashMap::new(),
            colors: Arc::default(),
            sketch: Arc::default(),
            world: Arc::default(),
            camera: None,
            bounds: Rc::default(),
            painted: Rc::default(),
            selected: HashSet::new(),
            pointer: None,
            hover: None,
            press: None,
            layer: Layer::default(),
            reading: None,
            coloring: None,
            sketching: None,
            focus: cx.focus_handle(),
            _watching: Vec::new(),
        }
    }

    fn save(&self, _: &App) -> Saved {
        Saved {
            connection: self.connection,
            state: json!({
                "column": self.column.as_ref().map(ToString::to_string),
                "color": self.color.as_ref().map(ToString::to_string),
            }),
            text: String::new(),
        }
    }

    fn title(&self, _: &App) -> SharedString {
        match &self.column {
            Some(column) => format!("Map: {column}").into(),
            None => "Map".into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::Map
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl MapDocument {
    pub fn is_of(&self, grid: &Entity<GridView>) -> bool {
        self.grid.as_ref().is_some_and(|own| own == grid)
    }

    /// Shows the rows of this grid from now on. When its editor runs
    /// something again, the new rows take their place.
    pub fn follow(
        &mut self,
        grid: Entity<GridView>,
        editor: Option<Entity<QueryEditor>>,
        cx: &mut Context<Self>,
    ) {
        let table = grid.read(cx).table.clone();
        self.grid = Some(grid.downgrade());
        self._watching = vec![
            cx.observe(&table, |this, _, cx| this.grid_changed(cx)),
            cx.observe(&grid, |this, _, cx| this.grid_changed(cx)),
            cx.on_release(|this, cx| this.layer.clear(cx)),
        ];
        if let Some(editor) = editor {
            let weak = editor.downgrade();
            self._watching.extend([
                cx.observe(&editor, |this, editor, cx| this.follow_next(editor, cx)),
                cx.observe_release(&grid, move |_, _, cx| {
                    let this = cx.weak_entity();
                    // It is gone only after this.
                    cx.defer(move |cx| {
                        if let Some((this, editor)) = this.upgrade().zip(weak.upgrade()) {
                            this.update(cx, |this, cx| this.follow_next(editor, cx));
                        }
                    });
                }),
            ]);
        }
        self.read(Duration::ZERO, cx);
    }

    /// Goes on with what the editor shows now. A result that was pinned is
    /// still there, and so stays on the map.
    fn follow_next(&mut self, editor: Entity<QueryEditor>, cx: &mut Context<Self>) {
        let next = editor.read(cx).results.read(cx).grid.clone();
        if self.grid().is_none() && !self.is_of(&next) {
            self.follow(next, Some(editor), cx);
        }
    }

    fn grid(&self) -> Option<Entity<GridView>> {
        self.grid.as_ref()?.upgrade()
    }

    fn grid_changed(&mut self, cx: &mut Context<Self>) {
        let Some(grid) = self.grid() else { return };
        let model = grid.read(cx).snapshot(cx);
        if !self.seen.as_ref().is_some_and(|seen| seen.is_same(&model)) {
            self.read(SETTLE, cx);
        }
        let rows = grid.read(cx).selected_rows(cx);
        let places = rows.iter().filter_map(|row| self.places.get(row).copied());
        let selected: HashSet<_> = places.collect();
        if selected != self.selected {
            self.selected = selected;
            self.reveal();
            cx.notify();
        }
    }

    /// Moves the map to the selected shapes if none of them can be seen.
    fn reveal(&mut self) {
        let (Some(camera), Some(shapes)) = (self.camera, &self.shapes) else {
            return;
        };
        let bounds = |ix: &usize| shapes.shapes.get(*ix)?.as_ref()?.bounds();
        let (width, height) = self.size();
        let seen = camera.seen(width, height);
        let mut selected = self.selected.iter().filter_map(bounds).peekable();
        if selected.peek().is_none() {
            return;
        }
        let selected: Vec<_> = selected.collect();
        if selected.iter().any(|bounds| bounds.touches(&seen)) {
            return;
        }
        if let Some(all) = selected.into_iter().reduce(Part::with) {
            let fit = Camera::fit(all, width, height, camera.scale);
            self.camera = Some(fit);
        }
    }

    fn size(&self) -> (f64, f64) {
        let size = self.bounds.borrow().size;
        (f32::from(size.width).into(), f32::from(size.height).into())
    }

    /// Reads the shapes of the grid again, once it has settled.
    fn read(&mut self, after: Duration, cx: &mut Context<Self>) {
        let Some(grid) = self.grid() else { return };
        let model = grid.read(cx).snapshot(cx);
        self.seen = Some(model.clone());
        self.reading = Some(cx.spawn(async move |this, cx| {
            if !after.is_zero() {
                cx.background_executor().timer(after).await;
            }
            Self::load(&this, grid.downgrade(), model, cx).await;
        }));
        cx.notify();
    }

    async fn load(
        this: &WeakEntity<Self>,
        grid: WeakEntity<GridView>,
        model: Model,
        cx: &mut AsyncApp,
    ) -> Option<()> {
        let (column, as_degrees, connection) = this
            .update(cx, |this, cx| {
                let columns = load::columns(&model);
                let name = this.column.as_ref();
                let known = name.and_then(|name| model.column_by_key(name));
                let column = known
                    .filter(|ix| columns.contains(ix))
                    .or(columns.first().copied());
                match column {
                    Some(column) => {
                        let name = model.columns[column].key.clone();
                        if this.column.replace(name.clone()) != Some(name) {
                            cx.emit(DocumentEvent::Changed);
                        }
                    }
                    None => {
                        // Another statement was run, or it is still running.
                        this.reading = None;
                        this.shapes = None;
                        this.places.clear();
                        this.selected.clear();
                        this.hover = None;
                        cx.notify();
                    }
                }
                let connections = State::global(cx).connections.read(cx);
                let connection = this.connection.and_then(|id| connections.connection(id));
                Some((column?, this.as_degrees, connection.cloned()))
            })
            .ok()??;
        let has_more = grid.read_with(cx, |grid, cx| grid.has_more(cx)).ok()?;
        let parse = move || load::parse(model, column);
        let mut parsed = cx.background_executor().spawn(async move { parse() }).await;
        let cut = parsed.cut();
        if !cut.is_empty() {
            let whole = grid.read_with(cx, |grid, cx| grid.whole_values(&cut, column, cx));
            if let Some(whole) = whole.ok()?
                && let Ok(values) = whole.await
            {
                let complete = move || {
                    parsed.complete(values);
                    parsed
                };
                parsed = cx
                    .background_executor()
                    .spawn(async move { complete() })
                    .await;
            }
        }
        let shapes = load::place(parsed, connection, has_more, as_degrees, cx).await;
        let places = shapes.rows.iter().copied().zip(0..).collect();
        this.update(cx, |this, cx| this.got(shapes, places, cx))
            .ok()
    }

    fn got(&mut self, shapes: Shapes, places: HashMap<RowId, usize>, cx: &mut Context<Self>) {
        let old = self.shapes.replace(Arc::new(shapes));
        let new = self.shapes.as_ref();
        // Shapes in another place need another look. More of the same don't.
        let had = old.as_ref().and_then(|old| old.bounds);
        let has = new.and_then(|new| new.bounds);
        let is_apart = !matches!((had, has), (Some(had), Some(has)) if had.touches(&has));
        let place = |shapes: Option<&Arc<Shapes>>| shapes.map(|shapes| shapes.place);
        if is_apart || place(old.as_ref()) != place(new) {
            self.camera = None;
        }
        self.reading = None;
        self.places = places;
        self.selected.clear();
        self.hover = None;
        self.sketching = None;
        self.sketch = Arc::default();
        self.recolor(cx);
        self.grid_changed(cx);
        cx.notify();
    }

    fn recolor(&mut self, cx: &mut Context<Self>) {
        let Some(shapes) = self.shapes.clone() else {
            return;
        };
        let column = self.color.as_ref();
        let column = column.and_then(|name| shapes.model.column_by_key(name));
        let work = cx.background_spawn(async move { load::color(&shapes, column) });
        self.coloring = Some(cx.spawn(async move |this, cx| {
            let colors = work.await;
            let _ = this.update(cx, |this, cx| {
                this.colors = Arc::new(colors);
                this.coloring = None;
                cx.notify();
            });
        }));
    }

    /// Prepares shapes for how close they are looked at now.
    fn check_sketch(&mut self, camera: Camera, cx: &mut Context<Self>) {
        let Some(shapes) = self.shapes.clone() else {
            return;
        };
        let now = self.sketch.scale;
        if camera.scale <= now && camera.scale > now / 8. {
            return;
        }
        let scale = camera.scale.log2().ceil().exp2();
        if self.sketching.as_ref().is_some_and(|(at, _)| *at == scale) {
            return;
        }
        let needs_world = shapes.place != Place::Plain;
        // Dropping the task tells the work to stop.
        let (alive, stopped) = async_channel::bounded::<()>(1);
        let work = cx.background_spawn(async move {
            let is_stopped = || stopped.is_closed();
            let sketch = geo::sketch(&shapes.shapes, scale, is_stopped)?;
            let world = match needs_world {
                true => geo::sketch(world(), scale, is_stopped)?,
                false => Sketch::default(),
            };
            Some((sketch, world))
        });
        let task = cx.spawn(async move |this, cx| {
            let _alive = alive;
            let Some((sketch, world)) = work.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.sketch = Arc::new(sketch);
                this.world = Arc::new(world);
                this.sketching = None;
                cx.notify();
            });
        });
        self.sketching = Some((scale, task));
    }

    fn limits(&self) -> (f64, f64) {
        let shapes = self.shapes.as_ref();
        match shapes.map(|shapes| (shapes.place, shapes.bounds)) {
            Some((Place::Plain, Some(bounds))) => {
                let fit = self.fit_camera(bounds, Place::Plain).scale;
                (fit / 100., fit * 1e6)
            }
            _ => (WORLD, WORLD * 24f64.exp2()),
        }
    }

    fn fit_camera(&self, bounds: Part, place: Place) -> Camera {
        let (width, height) = self.size();
        let is_point = bounds.min == bounds.max;
        let closest = match (place, is_point) {
            (Place::Plain, true) => 20.,
            (Place::Plain, false) => f64::MAX,
            (_, true) => WORLD * 13f64.exp2(),
            (_, false) => WORLD * 20f64.exp2(),
        };
        Camera::fit(bounds, width, height, closest)
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        self.camera = None;
        cx.notify();
    }

    fn zoom(&mut self, by: f64, at: Spot, cx: &mut Context<Self>) {
        let (min, max) = self.limits();
        if let Some(camera) = &mut self.camera {
            *camera = camera.zoomed(by, at, min, max);
            self.hover = None;
            cx.notify();
        }
    }

    fn shift(&mut self, x: f64, y: f64, cx: &mut Context<Self>) {
        if let Some(camera) = &mut self.camera {
            *camera = camera.moved(x, y);
            // Not so far that nothing is left to find the way back.
            let shapes = self.shapes.as_ref();
            let bounds = match shapes.map(|shapes| (shapes.place, shapes.bounds)) {
                Some((Place::Plain, bounds)) => bounds,
                _ => Some(Part {
                    min: Spot::new(0., 0.),
                    max: Spot::new(1., 1.),
                }),
            };
            if let Some(bounds) = bounds {
                let center = &mut camera.center;
                center.x = center.x.clamp(bounds.min.x, bounds.max.x);
                center.y = center.y.clamp(bounds.min.y, bounds.max.y);
            }
            cx.notify();
        }
    }

    /// From the middle of the map, in pixels.
    fn off_middle(&self, position: Point<Pixels>) -> Spot {
        let from = position - self.bounds.borrow().center();
        Spot::new(f32::from(from.x).into(), f32::from(from.y).into())
    }

    fn at(&self, position: Point<Pixels>) -> Option<usize> {
        let camera = self.camera?;
        let place = camera.to_map(self.off_middle(position));
        self.sketch
            .at(place, (REACH + f64::from(DOT) / 2.) / camera.scale)
    }

    fn click(&mut self, position: Point<Pixels>, adds: bool, cx: &mut Context<Self>) {
        let hit = self.at(position);
        match (hit, adds) {
            (Some(ix), true) => {
                if !self.selected.remove(&ix) {
                    self.selected.insert(ix);
                }
            }
            (None, true) => return,
            (hit, false) => self.selected = hit.into_iter().collect(),
        }
        self.tell_grid(cx);
        cx.notify();
    }

    fn tell_grid(&mut self, cx: &mut Context<Self>) {
        let (Some(grid), Some(shapes)) = (self.grid(), &self.shapes) else {
            return;
        };
        let rows = self.selected.iter().map(|ix| shapes.rows[*ix]);
        let rows: Vec<_> = rows.collect();
        grid.update(cx, |grid, cx| grid.select_rows(&rows, cx));
    }

    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        if keys.modifiers.control || keys.modifiers.alt || keys.modifiers.platform {
            return;
        }
        let middle = Spot::new(0., 0.);
        match keys.key.as_str() {
            "left" => self.shift(80., 0., cx),
            "right" => self.shift(-80., 0., cx),
            "up" => self.shift(0., 80., cx),
            "down" => self.shift(0., -80., cx),
            "+" | "=" => self.zoom(1.5, middle, cx),
            "-" => self.zoom(1. / 1.5, middle, cx),
            "0" => self.fit(cx),
            "escape" => {
                self.selected.clear();
                self.tell_grid(cx);
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

#[cfg(test)]
impl MapDocument {
    pub fn is_ready(&self) -> bool {
        self.reading.is_none()
            && self.coloring.is_none()
            && self.sketching.is_none()
            && self.camera.is_some()
            && self.sketch.scale > 0.
    }

    pub fn has_shapes(&self) -> bool {
        self.shapes.is_some()
    }

    pub fn shapes(&self) -> &Shapes {
        self.shapes.as_ref().unwrap()
    }

    pub fn colors(&self) -> &Colors {
        &self.colors
    }

    pub fn color_by(&mut self, column: &str, cx: &mut Context<Self>) {
        self.color = Some(SharedString::new(column));
        self.recolor(cx);
    }

    pub fn selected(&self) -> Vec<usize> {
        let mut selected: Vec<_> = self.selected.iter().copied().collect();
        selected.sort_unstable();
        selected
    }

    /// Clicks in the middle of a shape.
    pub fn click_on(&mut self, ix: usize, adds: bool, cx: &mut Context<Self>) {
        let shape = self.shapes().shapes[ix].as_ref().unwrap();
        let bounds = shape.bounds().unwrap();
        let middle = Spot::new(
            (bounds.min.x + bounds.max.x) / 2.,
            (bounds.min.y + bounds.max.y) / 2.,
        );
        let at = self.camera.unwrap().to_screen(middle);
        let at = self.bounds.borrow().center() + point(px(at.x as f32), px(at.y as f32));
        self.click(at, adds, cx);
    }
}

/// Read once, for all maps.
fn world() -> &'static [Option<Geometry>] {
    static WORLD: std::sync::OnceLock<Vec<Option<Geometry>>> = std::sync::OnceLock::new();
    WORLD.get_or_init(geo::borders)
}

// How it looks.
impl MapDocument {
    #[allow(clippy::too_many_arguments)]
    fn choice(
        &self,
        id: &'static str,
        label: &'static str,
        now: Option<SharedString>,
        none: Option<&'static str>,
        options: Vec<SharedString>,
        set: fn(&mut Self, Option<SharedString>, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let value = now.clone().unwrap_or(none.unwrap_or_default().into());
        let first = none.map(|none| (None, SharedString::from(none)));
        let options = options.into_iter().map(|name| (Some(name.clone()), name));
        let options: Vec<_> = first.into_iter().chain(options).collect();
        let button = ui::select_button(id, value, cx)
            .min_w(ui::size(130.))
            .dropdown_menu(move |mut menu, _, _| {
                for (option, name) in options.clone() {
                    let this = this.clone();
                    let is_on = option == now;
                    menu = menu.item(PopupMenuItem::new(name).checked(is_on).on_click(
                        move |_, _, cx| {
                            let option = option.clone();
                            let _ = this.update(cx, |this, cx| {
                                set(this, option, cx);
                                cx.emit(DocumentEvent::Changed);
                                cx.notify();
                            });
                        },
                    ));
                }
                menu
            });
        h_flex()
            .flex_shrink_0()
            .gap(ui::size(8.))
            .body()
            .child(div().text_color(cx.look().quiet).child(label))
            .child(button)
    }

    fn controls(&self, shapes: &Shapes, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let name = |ix: &usize| shapes.model.columns[*ix].key.clone();
        let places = load::columns(&shapes.model);
        let others = (0..shapes.model.columns.len()).filter(|ix| !places.contains(ix));
        let others: Vec<_> = others.map(|ix| name(&ix)).collect();
        let places: Vec<_> = places.iter().map(name).collect();
        let color = self.color.clone().filter(|name| others.contains(name));
        let title = self.column.clone().unwrap_or("Map".into());
        ui::bar()
            .flex_wrap()
            .py(ui::size(8.))
            .gap(ui::size(12.))
            .child(div().min_w_0().truncate().part_title().child(title))
            .child(
                div()
                    .flex_shrink_0()
                    .body()
                    .text_color(cx.look().quiet)
                    .child(ui::count(shapes.rows.len(), "row", "rows")),
            )
            .when(self.reading.is_some(), |bar| {
                bar.child(Spinner::new().small())
            })
            .child(ui::gap())
            .when(places.len() > 1, |bar| {
                let now = self.column.clone();
                bar.child(self.choice(
                    "column",
                    "Shapes",
                    now,
                    None,
                    places,
                    |this, name, cx| {
                        this.column = name;
                        this.camera = None;
                        this.read(Duration::ZERO, cx);
                    },
                    cx,
                ))
            })
            .child(self.choice(
                "color",
                "Color",
                color,
                Some("nothing"),
                others,
                |this, name, cx| {
                    this.color = name;
                    this.recolor(cx);
                },
                cx,
            ))
            .when(shapes.could_be_degrees || self.as_degrees, |bar| {
                bar.child(
                    ui::plain_button("degrees", "Longitude and latitude")
                        .selected(self.as_degrees)
                        .tooltip("Take the numbers for longitude and latitude")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.as_degrees = !this.as_degrees;
                            this.read(Duration::ZERO, cx);
                        })),
                )
            })
    }

    fn zoom_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let run = move |zoom: Zoom, _: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                let middle = Spot::new(0., 0.);
                match zoom {
                    Zoom::Out => this.zoom(0.5, middle, cx),
                    Zoom::In => this.zoom(2., middle, cx),
                    Zoom::Full | Zoom::Fit => this.fit(cx),
                }
            });
        };
        zoom_buttons(None, run, cx)
    }

    fn legend(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let look = cx.look();
        let title = self.color.clone()?;
        if self.colors.labels.is_empty() {
            return None;
        }
        let palette = draw::palette(&self.colors, cx);
        let rows = palette.into_iter().zip(&self.colors.labels);
        let rows = rows.map(|(color, label)| {
            h_flex()
                .gap(ui::size(8.))
                .child(
                    div()
                        .size(ui::size(10.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(color),
                )
                .child(div().truncate().child(one_line(label)))
        });
        Some(
            v_flex()
                .absolute()
                .top_3()
                .left_3()
                .max_w(px(220.))
                .px(ui::size(12.))
                .py(ui::size(10.))
                .gap(ui::size(4.))
                .rounded(ui::size(14.))
                .bg(look.raised)
                .shadow_md()
                .small_text()
                .text_color(look.text)
                .child(div().truncate().title_font().child(title))
                .children(rows),
        )
    }

    fn tooltip(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let look = *cx.look();
        let (ix, pointer) = (self.hover?, self.pointer?);
        let shapes = self.shapes.as_ref()?;
        let row = *shapes.rows.get(ix)?;
        let bounds = *self.bounds.borrow();
        let at = pointer - bounds.origin;
        let is_right = at.x > bounds.size.width / 2.;
        let is_low = at.y > bounds.size.height / 2.;
        let geometry = load::columns(&shapes.model);
        let shown = shapes.model.shown.iter().map(|shown| shown.column);
        let mut columns: Vec<_> = shown.filter(|column| !geometry.contains(column)).collect();
        // What the color stands for comes first, for those who can't tell it.
        let by = |column: &usize| Some(&shapes.model.columns[*column].key) != self.color.as_ref();
        columns.sort_by_key(by);
        let more = columns.len().saturating_sub(MAX_VALUES);
        let rows = columns.into_iter().take(MAX_VALUES).map(|column| {
            let value = shapes.model.cell(row, column).text();
            h_flex()
                .gap(ui::size(12.))
                .child(
                    div()
                        .w(px(100.))
                        .flex_shrink_0()
                        .truncate()
                        .text_color(look.quiet)
                        .child(shapes.model.columns[column].key.clone()),
                )
                .child(div().truncate().map(|this| match value {
                    Some(text) => this.child(one_line(text)),
                    None => this.text_color(look.quiet).child("NULL"),
                }))
        });
        let rows: Vec<_> = rows.collect();
        if rows.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .absolute()
                .map(|this| match is_right {
                    true => this.right(bounds.size.width - at.x + px(12.)),
                    false => this.left(at.x + px(12.)),
                })
                .map(|this| match is_low {
                    true => this.bottom(bounds.size.height - at.y),
                    false => this.top(at.y),
                })
                .max_w(px(320.))
                .px(ui::size(14.))
                .py(ui::size(12.))
                .gap(ui::size(4.))
                .rounded(ui::size(14.))
                .bg(look.raised)
                .shadow_md()
                .small_text()
                .text_color(look.text)
                .children(rows)
                .when(more > 0, |this| {
                    let more = format!("and {}", ui::count(more, "more column", "more columns"));
                    this.child(div().text_color(look.quiet).child(more))
                }),
        )
    }

    /// Whom the background is from, and where the pointer is.
    fn corner(&self, shapes: &Shapes, has_tiles: bool, cx: &App) -> impl IntoElement + use<> {
        let look = *cx.look();
        let label = move || {
            div()
                .absolute()
                .bottom_0()
                .px(ui::size(8.))
                .py(ui::size(4.))
                .bg(look.sheet.opacity(0.85))
                .small_text()
                .text_color(look.quiet)
        };
        let credit: SharedString = match has_tiles {
            true => tiles::credit(cx).into(),
            false => BORDERS_SOURCE.into(),
        };
        let license = tiles::license(cx).filter(|_| has_tiles);
        let place = self.pointer.zip(self.camera).map(|(pointer, camera)| {
            let at = shapes.place.back(camera.to_map(self.off_middle(pointer)));
            match shapes.place {
                Place::Plain => format!("{:.3}, {:.3}", at.x, at.y),
                _ => format!(
                    "{:.5}° {}, {:.5}° {}",
                    at.y.abs(),
                    if at.y < 0. { "S" } else { "N" },
                    at.x.abs(),
                    if at.x < 0. { "W" } else { "E" },
                ),
            }
        });
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .children(place.map(|place| label().left_0().child(place)))
            .when(shapes.place != Place::Plain, |this| {
                this.child(label().right_0().id("credit").child(credit).when_some(
                    license,
                    |this, url| {
                        this.cursor_pointer()
                            .on_click(move |_, _, cx| cx.open_url(url))
                    },
                ))
            })
    }

    fn canvas(&self, shapes: &Shapes, has_tiles: bool, cx: &App) -> impl IntoElement + use<> {
        let size = self.bounds.clone();
        let look = cx.look();
        let scheme = [look.sheet, look.water.1, look.quiet, look.accent];
        let key = self.camera.map(|camera| Key {
            camera,
            bounds: *self.bounds.borrow(),
            sketch: self.sketch.clone(),
            world: self.world.clone(),
            colors: self.colors.clone(),
            scheme,
            has_tiles,
        });
        let pictures = match has_tiles {
            true => self.layer.pictures(),
            false => Vec::new(),
        };
        let is_colored = self.color.is_some();
        let is_plain = shapes.place == Place::Plain;
        let marked: Vec<_> = self
            .selected
            .iter()
            .map(|ix| (*ix, true))
            .chain(self.hover.map(|ix| (ix, false)))
            .collect();
        let painted = self.painted.clone();
        canvas(
            move |bounds, window, _| {
                if *size.borrow() != bounds {
                    *size.borrow_mut() = bounds;
                    // The camera depends on it.
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            move |bounds, (), window, cx| {
                let Some(mut key) = key else { return };
                key.bounds = bounds;
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    match (is_plain, has_tiles) {
                        (true, _) => draw::grid(key.camera, bounds, window, cx),
                        // The sea, with the countries on it.
                        (false, false) => {
                            window.paint_quad(fill(bounds, cx.look().water.1));
                        }
                        (false, true) => {}
                    }
                    tiles::paint(&pictures, key.camera, bounds, window);
                    let mut painted = painted.borrow_mut();
                    if painted.as_ref().is_none_or(|(old, _)| *old != key) {
                        let painting = paint(&key, bounds, cx);
                        *painted = Some((key.clone(), painting));
                    }
                    if let Some((_, painting)) = painted.as_ref() {
                        painting.paint(window, cx);
                    }
                    let mut painting = Painting::default();
                    let look = *cx.look();
                    // One that no value has. Larger as well, as not everybody
                    // can tell the colors.
                    let chosen = if is_colored { look.text } else { look.key };
                    let marks = [
                        (chosen, 0.45, 1., 2.5, CHOSEN_DOT),
                        (look.text, 0.12, 0.6, 1.5, DOT),
                    ];
                    let mut pens = marks.map(|(color, fill, line, width, radius)| {
                        let style = Style {
                            fill: Some(color.opacity(fill)),
                            line: color.opacity(line),
                            width,
                            dot: color,
                            radius,
                        };
                        Pen::new(key.camera, bounds, style)
                    });
                    for (ix, is_selected) in marked {
                        if let Some(Some(drawing)) = key.sketch.drawings.get(ix) {
                            pens[usize::from(!is_selected)].draw(&drawing.shape, &drawing.bounds);
                        }
                    }
                    for pen in pens {
                        pen.finish(&mut painting);
                    }
                    painting.paint(window, cx);
                });
            },
        )
        .size_full()
    }

    fn map(&mut self, shapes: &Shapes, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (width, height) = self.size();
        let is_plain = shapes.place == Place::Plain;
        let has_tiles = !is_plain && tiles::ON.get(cx);
        if self.camera.is_none()
            && width > 0.
            && let Some(bounds) = shapes.bounds
        {
            self.camera = Some(self.fit_camera(bounds, shapes.place));
        }
        if let Some(camera) = self.camera {
            self.check_sketch(camera, cx);
            if has_tiles {
                let mut layer = std::mem::take(&mut self.layer);
                layer.look(camera.seen(width, height), camera, cx);
                self.layer = layer;
            }
        }
        let is_moving = self.press.is_some_and(|(_, _, moved)| moved);
        div()
            .id("map")
            .relative()
            .size_full()
            .overflow_hidden()
            .map(|this| match (is_moving, self.hover) {
                (true, _) => this.cursor_grabbing(),
                (false, Some(_)) => this.cursor_pointer(),
                (false, None) => this.cursor_default(),
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.press = Some((event.position, event.position, false));
                    this.focus.focus(window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.moved(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    if let Some((_, _, false)) = this.press.take() {
                        let keys = event.modifiers;
                        this.click(event.position, keys.secondary(cx) || keys.shift, cx);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.press = None),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let turned = f32::from(event.delta.pixel_delta(px(40.)).y);
                let at = this.off_middle(event.position);
                this.zoom((f64::from(turned) / 200.).exp2(), at, cx);
                cx.stop_propagation();
            }))
            .on_hover(cx.listener(|this, is_inside: &bool, _, cx| {
                if !is_inside {
                    (this.pointer, this.hover) = (None, None);
                    cx.notify();
                }
            }))
            .child(self.canvas(shapes, has_tiles, cx))
            .children(self.legend(cx))
            .child(self.zoom_buttons(cx))
            .child(self.corner(shapes, has_tiles, cx))
            .when(!is_moving, |this| this.children(self.tooltip(cx)))
    }

    fn moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.pointer = Some(event.position);
        if event.pressed_button != Some(MouseButton::Left) {
            self.press = None;
        }
        match &mut self.press {
            Some((start, last, moved)) => {
                let far = event.position - *start;
                *moved |= f32::from(far.x).hypot(f32::from(far.y)) > STILL;
                if *moved {
                    let step = event.position - *last;
                    *last = event.position;
                    self.hover = None;
                    self.shift(f32::from(step.x).into(), f32::from(step.y).into(), cx);
                }
            }
            None => self.hover = self.at(event.position),
        }
        cx.notify();
    }
}

fn paint(key: &Key, bounds: Bounds<Pixels>, cx: &App) -> Painting {
    let mut painting = Painting::default();
    if !key.has_tiles {
        let look = cx.look();
        let style = Style {
            fill: Some(look.sheet),
            line: look.sheet.blend(look.quiet.opacity(0.45)),
            width: 1.,
            dot: look.quiet,
            radius: DOT,
        };
        let mut pen = Pen::new(key.camera, bounds, style);
        for country in key.world.drawings.iter().flatten() {
            pen.draw(&country.shape, &country.bounds);
        }
        pen.finish(&mut painting);
    }
    draw::shapes(
        &key.sketch,
        &key.colors,
        key.camera,
        bounds,
        cx,
        &mut painting,
    );
    painting
}

impl Focusable for MapDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MapDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = v_flex()
            .size_full()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, _, cx| this.key(event, cx)));
        let Some(shapes) = self.shapes.clone() else {
            let is_gone = self.grid().is_none();
            return view.child(match (self.reading.is_some(), is_gone) {
                (true, _) => ui::empty(Scene::Dive, "Reading the shapes…", ""),
                (false, true) => ui::empty(
                    Scene::Sleep,
                    "The rows of this map are gone",
                    "Open it from a result again.",
                ),
                (false, false) => ui::empty(
                    Scene::Float,
                    "These rows have no shapes",
                    "A map needs a column with places, lines, or areas.",
                ),
            });
        };
        let mut notes = shapes.notes.join(" ");
        if tiles::ON.get(cx)
            && let Some(problem) = &self.layer.problem
        {
            notes = format!("{notes} {problem}");
        }
        let view = view.child(self.controls(&shapes, cx));
        let view = match shapes.bounds {
            Some(_) => view.child(div().flex_1().min_h_0().child(self.map(&shapes, cx))),
            None => view.child(ui::empty(
                Scene::Float,
                "There is nothing to draw in this column",
                "All of its values are empty.",
            )),
        };
        view.when(!notes.trim().is_empty(), |this| {
            let note = ui::note(NoteKind::Info, notes.trim().to_owned(), cx);
            this.child(div().flex_shrink_0().p(ui::size(12.)).child(note))
        })
    }
}
