//! Paints the charts that the core lays out.

use std::{cell::RefCell, rc::Rc};

use crate::ui::{self, ActiveLook as _, Letters as _};
use gpui_kit::{
    component::{ActiveTheme as _, h_flex, v_flex},
    prelude::*,
    *,
};
use otterbase_core::chart::{
    self, Align, Chart, ChartKind, Hover, Look, OTHER, Paint, Plot, Shape, Theme,
};

/// Neighbors, and any two of the first four, can be told apart in every color
/// scheme, also by those who don't see all colors. The rest come close to each
/// other, so that every series has a [`Mark`] too.
const LIGHT: [u32; chart::MAX_SERIES] = [
    0x0e8a8c, 0x7c4752, 0x3e3edc, 0xb97e00, 0xf22493, 0x3a5a08, 0x8a67cf, 0xc6504e,
];
const DARK: [u32; chart::MAX_SERIES] = [
    0x58d0c8, 0xcf9268, 0x5889ff, 0xf3c95a, 0xd75db5, 0x5e9d10, 0xb2a3e9, 0xff5616,
];

/// The color of a series, the same in every chart.
pub fn series_color(series: usize, cx: &App) -> Hsla {
    let colors = if cx.theme().is_dark() { DARK } else { LIGHT };
    match colors.get(series) {
        Some(color) => rgb(*color).into(),
        None => cx.look().quiet,
    }
}

fn color(paint: Paint, cx: &App) -> Hsla {
    let look = cx.look();
    match paint {
        Paint::Series(OTHER) | Paint::Muted => look.quiet,
        Paint::Series(series) => series_color(series, cx),
        Paint::Grid => look.row_line,
        Paint::Text => look.text,
    }
}

/// A shape that belongs to a series, so that its color isn't the only sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Circle,
    Square,
    Triangle,
    Diamond,
    /// Pointing down.
    Wedge,
    Cross,
    Ring,
    Bar,
}

impl Mark {
    const ALL: [Self; chart::MAX_SERIES] = [
        Self::Circle,
        Self::Square,
        Self::Triangle,
        Self::Diamond,
        Self::Wedge,
        Self::Cross,
        Self::Ring,
        Self::Bar,
    ];

    /// The others that are too few to be shown have none.
    fn of(paint: Paint) -> Option<Self> {
        match paint {
            Paint::Series(series) => Self::ALL.get(series).copied(),
            _ => None,
        }
    }

    /// Its corners around the middle, for one that is two units wide.
    fn corners(self) -> &'static [(f32, f32)] {
        match self {
            Self::Circle | Self::Ring => &[],
            Self::Square => &[(-0.85, -0.85), (0.85, -0.85), (0.85, 0.85), (-0.85, 0.85)],
            Self::Triangle => &[(0., -1.05), (1.1, 0.85), (-1.1, 0.85)],
            Self::Diamond => &[(0., -1.2), (1.2, 0.), (0., 1.2), (-1.2, 0.)],
            Self::Wedge => &[(-1.1, -0.85), (1.1, -0.85), (0., 1.05)],
            Self::Bar => &[(-1.2, -0.45), (1.2, -0.45), (1.2, 0.45), (-1.2, 0.45)],
            Self::Cross => &[
                (-0.4, -1.1),
                (0.4, -1.1),
                (0.4, -0.4),
                (1.1, -0.4),
                (1.1, 0.4),
                (0.4, 0.4),
                (0.4, 1.1),
                (-0.4, 1.1),
                (-0.4, 0.4),
                (-1.1, 0.4),
                (-1.1, -0.4),
                (-0.4, -0.4),
            ],
        }
    }

    fn paint(self, middle: Point<Pixels>, radius: f32, color: Hsla, window: &mut Window) {
        if let Self::Circle | Self::Ring = self {
            let corner = middle - gpui_kit::point(px(radius), px(radius));
            let bounds = Bounds::new(corner, size(px(radius * 2.), px(radius * 2.)));
            let round = |fill| quad(bounds, px(radius), fill, px(0.), color, BorderStyle::Solid);
            window.paint_quad(match self {
                Self::Ring => PaintQuad {
                    border_widths: Edges::all(px(radius * 0.5)),
                    ..round(transparent_black())
                },
                _ => round(color),
            });
            return;
        }
        let corners = self.corners().iter();
        let corners: Vec<_> = corners
            .map(|(x, y)| middle + gpui_kit::point(px(x * radius), px(y * radius)))
            .collect();
        let mut path = PathBuilder::fill();
        path.add_polygon(&corners, true);
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

/// Which points of a line get a mark: not so many that they hide it.
fn marked(points: &[chart::Point]) -> impl Iterator<Item = &chart::Point> {
    const APART: f32 = 56.;
    let mut last = f32::NEG_INFINITY;
    points.iter().filter(move |point| {
        let is_far = point.x - last >= APART;
        if is_far {
            last = point.x;
        }
        is_far
    })
}

/// The colors on the screen, for a file.
pub fn chart_theme(cx: &App) -> Theme {
    let look = cx.look();
    // Files know nothing of what is behind a transparent color.
    let hex = |color: Hsla| {
        let color = Rgba::from(look.sheet.blend(color));
        let part = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
        format!(
            "#{:02x}{:02x}{:02x}",
            part(color.r),
            part(color.g),
            part(color.b)
        )
    };
    Theme {
        background: hex(look.sheet),
        text: hex(look.text),
        muted: hex(look.quiet),
        grid: hex(color(Paint::Grid, cx)),
        series: (0..chart::MAX_SERIES)
            .map(|series| hex(series_color(series, cx)))
            .collect(),
    }
}

/// A chart that fills its place and shows the values under the pointer.
pub struct ChartView {
    chart: Rc<Chart>,
    look: Look,
    /// Laid out for the size it last had.
    plot: Rc<RefCell<Plot>>,
    /// Where the pointer is, from the top left corner.
    pointer: Option<Point<Pixels>>,
}

impl ChartView {
    pub fn new(look: Look) -> Self {
        Self {
            chart: Rc::default(),
            look,
            plot: Rc::default(),
            pointer: None,
        }
    }

    pub fn set(&mut self, chart: Chart, cx: &mut Context<Self>) {
        self.chart = Rc::new(chart);
        self.plot = Rc::default();
        cx.notify();
    }

    pub fn chart(&self) -> &Chart {
        &self.chart
    }

    /// Nothing has to be told apart from a single series.
    fn has_marks(&self) -> bool {
        self.chart.series.len() > 1 || self.chart.kind == ChartKind::Pie
    }

    fn tooltip(&self, hover: &Hover, cx: &App) -> impl IntoElement + use<> {
        let look = *cx.look();
        let plot = self.plot.borrow();
        let is_right = hover.at.x > plot.width / 2.;
        let is_low = hover.at.y > plot.height / 2.;
        let has_names = hover.values.len() > 1 || !hover.title.contains(": ");
        let rows = hover.values.iter().map(|value| {
            h_flex()
                .gap(ui::size(8.))
                .child(swatch(value.color, self.has_marks()))
                .when(has_names, |this| {
                    this.child(
                        div()
                            .max_w(px(220.))
                            .truncate()
                            .text_color(look.quiet)
                            .child(value.name.clone()),
                    )
                })
                .child(div().flex_1())
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(value.text.clone()),
                )
        });
        v_flex()
            .absolute()
            .map(|this| match is_right {
                true => this.right(px(plot.width - hover.at.x + 12.)),
                false => this.left(px(hover.at.x + 12.)),
            })
            .map(|this| match is_low {
                true => this.bottom(px((plot.height - hover.at.y).max(0.))),
                false => this.top(px(hover.at.y.max(0.))),
            })
            .px(ui::size(10.))
            .py(ui::size(8.))
            .gap(ui::size(2.))
            .rounded(ui::size(10.))
            .bg(look.raised)
            .shadow_md()
            .small_text()
            .text_color(look.text)
            .child(
                div()
                    .max_w(px(300.))
                    .truncate()
                    .title_font()
                    .child(hover.title.clone()),
            )
            .children(rows)
    }
}

impl Render for ChartView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (chart, look, plot) = (self.chart.clone(), self.look, self.plot.clone());
        let has_marks = self.has_marks();
        let hover = self.pointer.and_then(|pointer| {
            let plot = self.plot.borrow();
            plot.hover(&self.chart, pointer.x.into(), pointer.y.into())
        });
        let origin = Rc::new(RefCell::new(Point::default()));
        let shown = hover.clone();
        let painted = origin.clone();
        let canvas = canvas(
            move |bounds, _, _| {
                *painted.borrow_mut() = bounds.origin;
                let size = (bounds.size.width.into(), bounds.size.height.into());
                let mut plot = plot.borrow_mut();
                if (plot.width, plot.height) != size {
                    *plot = Plot::new(&chart, size.0, size.1, look);
                }
                plot.shapes.clone()
            },
            move |bounds, shapes, window, cx| {
                for shape in &shapes {
                    paint(shape, has_marks, bounds.origin, window, cx);
                }
                if let Some(hover) = shown {
                    paint_hover(&hover, has_marks, bounds.origin, window, cx);
                }
            },
        );
        div()
            .id("chart")
            .relative()
            .size_full()
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                let pointer = event.position - *origin.borrow();
                if this.pointer != Some(pointer) {
                    this.pointer = Some(pointer);
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                if !inside {
                    this.pointer = None;
                    cx.notify();
                }
            }))
            .child(canvas.size_full())
            .children(hover.map(|hover| self.tooltip(&hover, cx)))
    }
}

/// A series in the tooltip.
fn swatch(series: usize, has_marks: bool) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let paint = Paint::Series(series);
            let mark = Mark::of(paint).filter(|_| has_marks);
            let mark = mark.unwrap_or(Mark::Square);
            mark.paint(bounds.center(), 4., color(paint, cx), window);
        },
    )
    .flex_shrink_0()
    .size(px(10.))
}

fn place(point: chart::Point, origin: Point<Pixels>) -> Point<Pixels> {
    origin + gpui_kit::point(px(point.x), px(point.y))
}

fn paint_hover(
    hover: &Hover,
    has_marks: bool,
    origin: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some((from, to)) = hover.line {
        let line = Shape::Line {
            points: vec![from, to],
            paint: Paint::Muted,
            width: 1.,
        };
        paint(&line, false, origin, window, cx);
    }
    for value in &hover.values {
        if let Some(center) = value.point {
            let dot = Shape::Dot {
                center,
                radius: 4.,
                paint: Paint::Series(value.color),
            };
            paint(&dot, has_marks, origin, window, cx);
        }
    }
}

fn paint(shape: &Shape, has_marks: bool, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let at = |point: &chart::Point| place(*point, origin);
    let sheet = cx.look().sheet;
    let mark_of = |paint: &Paint| Mark::of(*paint).filter(|_| has_marks);
    match shape {
        Shape::Line {
            points,
            paint,
            width,
        } => {
            let marks = |window: &mut Window, cx: &App| {
                for (mark, point) in mark_of(paint)
                    .into_iter()
                    .flat_map(|mark| marked(points).map(move |point| (mark, point)))
                {
                    // The ring sets it apart from the lines it lies on.
                    mark.paint(at(point), 6., sheet, window);
                    mark.paint(at(point), 4., color(*paint, cx), window);
                }
            };
            // Straight lines are sharper as rectangles.
            if let [from, to] = points.as_slice()
                && (from.x == to.x || from.y == to.y)
            {
                let (from, to) = (at(from), at(to));
                let size = match from.x == to.x {
                    true => size(px(*width), to.y - from.y),
                    false => size(to.x - from.x, px(*width)),
                };
                window.paint_quad(fill(Bounds::new(from, size), color(*paint, cx)));
                marks(window, cx);
                return;
            }
            let mut path = PathBuilder::stroke(px(*width));
            for (ix, point) in points.iter().enumerate() {
                match ix {
                    0 => path.move_to(at(point)),
                    _ => path.line_to(at(point)),
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color(*paint, cx));
            }
            marks(window, cx);
        }
        Shape::Area {
            points,
            paint,
            opacity,
        } => {
            let mut path = PathBuilder::fill();
            let points: Vec<_> = points.iter().map(at).collect();
            path.add_polygon(&points, true);
            if let Ok(path) = path.build() {
                window.paint_path(path, color(*paint, cx).opacity(*opacity));
            }
        }
        Shape::Bar {
            from,
            to,
            paint,
            round,
        } => {
            let bounds = Bounds::from_corners(at(from), at(to));
            let mark = mark_of(paint);
            // Only the names of the series have both ends round.
            if let (Some(mark), (true, true)) = (mark, round) {
                mark.paint(bounds.center(), 4.5, color(*paint, cx), window);
                return;
            }
            let radius = 5_f32.min((to.x - from.x) / 2.).min(to.y - from.y);
            let corner = |yes: bool| px(if yes { radius } else { 0. });
            let corners = Corners {
                top_left: corner(round.0),
                top_right: corner(round.0),
                bottom_left: corner(round.1),
                bottom_right: corner(round.1),
            };
            window.paint_quad(fill(bounds, color(*paint, cx)).corner_radii(corners));
            if let Some(mark) = mark
                && to.x - from.x >= 12.
                && to.y - from.y >= 14.
            {
                mark.paint(bounds.center(), 3., sheet, window);
            }
        }
        Shape::Dot {
            center,
            radius,
            paint,
        } => {
            // The ring keeps those apart that overlap.
            let mark = mark_of(paint).unwrap_or(Mark::Circle);
            mark.paint(at(center), radius + 1., sheet, window);
            mark.paint(at(center), *radius, color(*paint, cx), window);
        }
        Shape::Slice {
            center,
            radius,
            from,
            to,
            paint,
        } => {
            let middle = at(center);
            // Many short lines look round, and never get the direction wrong.
            let steps = ((to - from) * radius / 2.).ceil().max(2.) as usize;
            let mut points = vec![middle];
            for step in 0..=steps {
                let angle = from + (to - from) * step as f32 / steps as f32;
                let edge = gpui_kit::point(px(radius * angle.sin()), px(-radius * angle.cos()));
                points.push(middle + edge);
            }
            let mut path = PathBuilder::fill();
            path.add_polygon(&points, true);
            if let Ok(path) = path.build() {
                window.paint_path(path, color(*paint, cx));
            }
            let is_whole = to - from > std::f32::consts::TAU - 0.001;
            for edge in [points[1], points[points.len() - 1]] {
                let mut line = PathBuilder::stroke(px(2.));
                line.move_to(middle);
                line.line_to(edge);
                if let (Ok(line), false) = (line.build(), is_whole) {
                    window.paint_path(line, sheet);
                }
            }
            // In the middle of a slice that has room for it.
            if let Some(mark) = mark_of(paint)
                && (to - from) * radius * 0.7 >= 16.
            {
                let (angle, far) = ((from + to) / 2., radius * 0.7);
                let middle =
                    middle + gpui_kit::point(px(far * angle.sin()), px(-far * angle.cos()));
                mark.paint(middle, 4., sheet, window);
            }
        }
        Shape::Text {
            at: point,
            text,
            align,
            paint,
            size,
            bold,
        } => {
            let mut font = window.text_style().font();
            if *bold {
                font.weight = FontWeight::SEMIBOLD;
            }
            // Several lines can't be drawn at once.
            let text = SharedString::from(text.replace(['\n', '\r'], " "));
            let run = TextRun {
                len: text.len(),
                font,
                color: color(*paint, cx),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window
                .text_system()
                .shape_line(text, px(*size), &[run], None);
            let height = px(size * 1.4);
            let left = match align {
                Align::Left => px(0.),
                Align::Center => line.width() / 2.,
                Align::Right => line.width(),
            };
            let corner = at(point) - gpui_kit::point(left, height / 2.);
            let _ = line.paint(corner, height, TextAlign::Left, None, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Hsla, rgb};
    use otterbase_core::chart::{self, OTHER, Paint};

    use super::{DARK, LIGHT, Mark, marked};
    use crate::ui::look::contrast;

    /// What is left of a color for those who don't see all of them, in a space
    /// where distances are about as large as they look.
    fn seen(color: u32, by: &[[f32; 3]; 3]) -> [f32; 3] {
        let part = |shift: u32| {
            let value = (color >> shift & 0xff) as f32 / 255.;
            match value <= 0.04045 {
                true => value / 12.92,
                false => ((value + 0.055) / 1.055).powf(2.4),
            }
        };
        let times = |rows: &[[f32; 3]; 3], color: [f32; 3]| {
            rows.map(|row| (0..3).map(|ix| row[ix] * color[ix]).sum::<f32>())
        };
        let light = times(by, [part(16), part(8), part(0)]).map(|part| part.clamp(0., 1.));
        let cones = times(
            &[
                [0.412_221, 0.536_333, 0.051_446],
                [0.211_903, 0.680_700, 0.107_397],
                [0.088_302, 0.281_719, 0.629_979],
            ],
            light,
        );
        times(
            &[
                [0.210_454, 0.793_618, -0.004_072],
                [1.977_998, -2.428_592, 0.450_594],
                [0.025_904, 0.782_772, -0.808_676],
            ],
            cones.map(f32::cbrt),
        )
    }

    #[test]
    fn series_can_be_told_apart_by_everyone() {
        const EYES: [(&str, f32, [[f32; 3]; 3]); 4] = [
            ("all", 15., [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]),
            (
                "no red",
                10.,
                [
                    [0.152_286, 1.052_583, -0.204_868],
                    [0.114_503, 0.786_281, 0.099_216],
                    [-0.003_882, -0.048_116, 1.051_998],
                ],
            ),
            (
                "no green",
                10.,
                [
                    [0.367_322, 0.860_646, -0.227_968],
                    [0.280_085, 0.672_501, 0.047_413],
                    [-0.011_820, 0.042_940, 0.968_881],
                ],
            ),
            (
                "no blue",
                10.,
                [
                    [1.255_528, -0.076_749, -0.178_779],
                    [-0.078_411, 0.930_809, 0.147_602],
                    [0.004_733, 0.691_367, 0.303_900],
                ],
            ),
        ];
        for colors in [LIGHT, DARK] {
            for (eyes, least, by) in &EYES {
                let seen = colors.map(|color| seen(color, by));
                for one in 0..colors.len() {
                    for other in 0..one {
                        let apart = (0..3).map(|ix| (seen[one][ix] - seen[other][ix]).powi(2));
                        let apart = apart.sum::<f32>().sqrt() * 100.;
                        // The marks help with those further apart.
                        let least = if one < 4 || one - other == 1 {
                            *least
                        } else {
                            6.5
                        };
                        assert!(apart >= least, "{eyes}: {one} and {other}, {apart:.1}");
                    }
                }
            }
        }
    }

    #[test]
    fn series_stand_out_from_the_sheet_of_every_scheme() {
        let light = [0xffffff, 0xfdf6e3, 0xfbf1c7, 0xeff1f5].map(|sheet| (sheet, LIGHT));
        let dark = [0x173842, 0x002b36, 0x2e3440, 0x282828, 0x1e1e2e, 0x0a0a0a];
        let dark = dark.map(|sheet| (sheet, DARK));
        for (sheet, colors) in light.into_iter().chain(dark) {
            for color in colors {
                let (color, sheet): (Hsla, Hsla) = (rgb(color).into(), rgb(sheet).into());
                assert!(contrast(color, sheet) >= 3., "{color:?} on {sheet:?}");
            }
        }
    }

    #[test]
    fn every_series_has_a_shape_of_its_own() {
        let marks = (0..chart::MAX_SERIES).map(|series| Mark::of(Paint::Series(series)));
        let marks: Vec<_> = marks.map(|mark| mark.expect("a mark")).collect();
        for (ix, mark) in marks.iter().enumerate() {
            assert!(!marks[..ix].contains(mark), "{mark:?}");
        }
        assert_eq!(Mark::of(Paint::Series(OTHER)), None);
    }

    #[test]
    fn marks_leave_the_line_to_be_seen() {
        let points: Vec<_> = (0..100)
            .map(|x| chart::Point { x: x as f32, y: 0. })
            .collect();
        let marked: Vec<_> = marked(&points).map(|point| point.x).collect();
        assert_eq!(marked, [0., 56.]);
    }
}
