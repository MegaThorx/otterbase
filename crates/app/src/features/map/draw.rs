//! Paints shapes. Everything here is in pixels of the screen.

use std::{collections::HashSet, sync::Arc};

use gpui_kit::{component::ActiveTheme as _, *};
use otterbase_core::geo::{
    Bounds as Part, Camera, Colors, Geometry, Point as Place, Sketch, clip_line, clip_ring,
};

use crate::ui::{ActiveLook as _, series_color};

/// Half the size of a point.
pub const DOT: f32 = 6.;
/// The same of one that is selected.
pub const CHOSEN_DOT: f32 = 9.;
/// So far beyond the edge everything is still drawn, so that no cut is seen.
const MARGIN: f64 = 24.;
/// Points in the same place, in pixels, are drawn once.
const CELL: f32 = 1.5;

/// Paths and dots, ready to paint. They stay the same until the camera moves.
#[derive(Clone, Default)]
pub struct Painting {
    paths: Vec<(Path, Hsla)>,
    dots: Vec<(Point<Pixels>, Hsla, f32)>,
}

pub struct Style {
    pub fill: Option<Hsla>,
    pub line: Hsla,
    pub width: f32,
    pub dot: Hsla,
    /// Half the size of a point.
    pub radius: f32,
}

/// Collects shapes of one style, as few large paths are much faster than many
/// small ones.
pub struct Pen {
    camera: Camera,
    seen: Part,
    middle: Point<Pixels>,
    fill: PathBuilder,
    line: PathBuilder,
    has_fill: bool,
    has_line: bool,
    dots: Vec<Point<Pixels>>,
    cells: HashSet<(i32, i32)>,
    style: Style,
}

impl Pen {
    pub fn new(camera: Camera, bounds: Bounds<Pixels>, style: Style) -> Self {
        let (width, height) = (bounds.size.width.into(), bounds.size.height.into());
        let mut line = PathBuilder::stroke(px(style.width));
        if let PathStyle::Stroke(options) = &mut line.style {
            options.line_join = LineJoin::Bevel;
        }
        Self {
            seen: camera
                .seen(f32::into(width), f32::into(height))
                .grown(MARGIN / camera.scale),
            camera,
            middle: bounds.center(),
            // Rings go around the right way, so shapes that overlap can be
            // filled together.
            fill: PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
                fill_rule: FillRule::NonZero,
            })),
            line,
            has_fill: false,
            has_line: false,
            dots: Vec::new(),
            cells: HashSet::new(),
            style,
        }
    }

    fn at(&self, place: Place) -> Point<Pixels> {
        let place = self.camera.to_screen(place);
        self.middle + point(px(place.x as f32), px(place.y as f32))
    }

    fn line(&mut self, line: &[Place], is_whole: bool) {
        let parts = match is_whole {
            true => vec![line.to_vec()],
            false => clip_line(line, &self.seen),
        };
        for part in parts {
            let mut points = part.into_iter().map(|place| self.at(place));
            let Some(first) = points.next() else { continue };
            let points: Vec<_> = points.collect();
            self.line.move_to(first);
            for point in points {
                self.line.line_to(point);
            }
            self.has_line = true;
        }
    }

    pub fn draw(&mut self, shape: &Geometry, bounds: &Part) {
        if !self.seen.touches(bounds) {
            return;
        }
        let is_whole = self.seen.holds(bounds);
        for rings in &shape.polygons {
            for ring in rings {
                if self.style.fill.is_some() {
                    let clipped;
                    let ring = match is_whole {
                        true => ring,
                        false => {
                            clipped = clip_ring(ring, &self.seen);
                            &clipped
                        }
                    };
                    let points: Vec<_> = ring.iter().map(|place| self.at(*place)).collect();
                    if points.len() > 2 {
                        self.fill.add_polygon(&points, true);
                        self.has_fill = true;
                    }
                }
                if self.style.width > 0. {
                    self.line(ring, is_whole);
                }
            }
        }
        for line in &shape.lines {
            self.line(line, is_whole);
        }
        for place in &shape.points {
            if self.seen.has(*place) {
                let at = self.at(*place);
                let cell = |value: Pixels| (f32::from(value) / CELL).round() as i32;
                if self.cells.insert((cell(at.x), cell(at.y))) {
                    self.dots.push(at);
                }
            }
        }
    }

    pub fn finish(self, into: &mut Painting) {
        if let (true, Some(color)) = (self.has_fill, self.style.fill)
            && let Ok(path) = self.fill.build()
        {
            into.paths.push((path, color));
        }
        if self.has_line
            && let Ok(path) = self.line.build()
        {
            into.paths.push((path, self.style.line));
        }
        let (color, radius) = (self.style.dot, self.style.radius);
        into.dots
            .extend(self.dots.into_iter().map(|dot| (dot, color, radius)));
    }
}

impl Painting {
    pub fn paint(&self, window: &mut Window, cx: &mut App) {
        for (path, color) in &self.paths {
            window.paint_path(path.clone(), *color);
        }
        // Keeps those apart that overlap, and stands out from land and sea.
        let ring = cx.look().field;
        for (dot, color, radius) in &self.dots {
            let radius = px(*radius);
            let corner = *dot - point(radius, radius);
            let bounds = Bounds::new(corner, size(radius * 2., radius * 2.));
            window.paint_quad(quad(
                bounds,
                radius,
                *color,
                px(1.5),
                ring,
                BorderStyle::Solid,
            ));
        }
    }
}

pub fn shapes(
    sketch: &Sketch,
    colors: &Colors,
    camera: Camera,
    bounds: Bounds<Pixels>,
    cx: &App,
    into: &mut Painting,
) {
    let palette = palette(colors, cx);
    let mut pens: Vec<_> = palette
        .into_iter()
        .map(|color| {
            let style = Style {
                fill: Some(color.opacity(0.35)),
                line: color,
                width: 1.,
                dot: color,
                radius: DOT,
            };
            Pen::new(camera, bounds, style)
        })
        .collect();
    for (ix, drawing) in sketch.drawings.iter().enumerate() {
        let color = colors.of.get(ix).copied().unwrap_or(0);
        if let (Some(drawing), Some(pen)) = (drawing, pens.get_mut(usize::from(color))) {
            pen.draw(&drawing.shape, &drawing.bounds);
        }
    }
    for pen in pens {
        pen.finish(into);
    }
}

/// One color for each label, and one if there are none.
pub fn palette(colors: &Colors, cx: &App) -> Vec<Hsla> {
    let count = colors.labels.len().max(1);
    let own = count - usize::from(colors.has_rest);
    let muted = cx.look().quiet;
    (0..count)
        .map(|ix| match (ix < own, colors.is_scale) {
            (false, _) => muted,
            (true, false) => series_color(ix, cx),
            (true, true) => {
                // Away from the background, the more there is.
                let share = ix as f32 / (own - 1).max(1) as f32;
                let (from, to) = match cx.theme().is_dark() {
                    true => (0.32, 0.82),
                    false => (0.76, 0.26),
                };
                hsla(0.58, 0.75, from + (to - from) * share, 1.)
            }
        })
        .collect()
}

/// Lines at round numbers, for shapes that are nowhere on earth.
pub fn grid(camera: Camera, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let (width, height): (f32, f32) = (bounds.size.width.into(), bounds.size.height.into());
    let seen = camera.seen(width.into(), height.into());
    // About one line for every 120 pixels.
    let rough = 120. / camera.scale;
    let power = 10f64.powf(rough.log10().floor());
    let step = [1., 2., 5., 10.]
        .map(|factor| factor * power)
        .into_iter()
        .find(|step| *step >= rough)
        .unwrap_or(rough);
    let decimals = (-step.log10().floor()).clamp(0., 12.) as usize;
    let color = cx.look().row_line;
    let text = cx.look().quiet;
    let mut line = |is_upright: bool, value: f64| {
        let place = match is_upright {
            true => Place::new(value, 0.),
            false => Place::new(0., value),
        };
        let at = camera.to_screen(place);
        let middle = bounds.center();
        // North is up, but numbers grow downward on the screen.
        let number = if is_upright { value } else { -value };
        let label = format!("{:.decimals$}", number + 0.);
        let (origin, extent, corner) = match is_upright {
            true => {
                let x = middle.x + px(at.x as f32);
                (
                    point(x, bounds.top()),
                    size(px(1.), bounds.size.height),
                    point(x + px(4.), bounds.top() + px(4.)),
                )
            }
            false => {
                let y = middle.y + px(at.y as f32);
                (
                    point(bounds.left(), y),
                    size(bounds.size.width, px(1.)),
                    point(bounds.left() + px(4.), y + px(2.)),
                )
            }
        };
        window.paint_quad(fill(Bounds::new(origin, extent), color));
        let run = TextRun {
            len: label.len(),
            font: window.text_style().font(),
            color: text,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window
            .text_system()
            .shape_line(label.into(), px(11.), &[run], None);
        let _ = shaped.paint(corner, px(15.), TextAlign::Left, None, window, cx);
    };
    for (is_upright, from, to) in [
        (true, seen.min.x, seen.max.x),
        (false, seen.min.y, seen.max.y),
    ] {
        let first = (from / step).ceil();
        // Far away from zero, a step may be too small to count.
        for ix in 0..200 {
            let value = (first + f64::from(ix)) * step;
            if value > to || !value.is_finite() {
                break;
            }
            line(is_upright, value);
        }
    }
}

/// What the picture is made of, to see whether it is still right.
#[derive(Clone)]
pub struct Key {
    pub camera: Camera,
    pub bounds: Bounds<Pixels>,
    pub sketch: Arc<Sketch>,
    pub world: Arc<Sketch>,
    pub colors: Arc<Colors>,
    /// Another color scheme needs another painting.
    pub scheme: [Hsla; 4],
    pub has_tiles: bool,
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.camera == other.camera
            && self.bounds == other.bounds
            && Arc::ptr_eq(&self.sketch, &other.sketch)
            && Arc::ptr_eq(&self.world, &other.world)
            && Arc::ptr_eq(&self.colors, &other.colors)
            && self.scheme == other.scheme
            && self.has_tiles == other.has_tiles
    }
}
