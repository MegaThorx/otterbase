//! Paints the charts that the core lays out.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    component::{ActiveTheme as _, h_flex, v_flex},
    prelude::*,
    *,
};
use otterbase_core::chart::{self, Align, Chart, Hover, Look, OTHER, Paint, Plot, Shape, Theme};

/// Chosen so that neighbors can be told apart, also by those who don't see
/// all colors, on each of the two backgrounds.
const LIGHT: [u32; chart::MAX_SERIES] = [
    0x257de0, 0xf47230, 0x00b894, 0xf2a600, 0xee7fac, 0x008a17, 0x6a4ce2, 0xec4647,
];
const DARK: [u32; chart::MAX_SERIES] = [
    0x338ced, 0xe76624, 0x00a888, 0xd28e05, 0xe24d8b, 0x0aac23, 0x9887ef, 0xeb6263,
];

/// The color of a series, the same in every chart.
pub fn series_color(series: usize, cx: &App) -> Hsla {
    let colors = if cx.theme().is_dark() { DARK } else { LIGHT };
    match colors.get(series) {
        Some(color) => rgb(*color).into(),
        None => cx.theme().muted_foreground,
    }
}

fn color(paint: Paint, cx: &App) -> Hsla {
    let theme = cx.theme();
    match paint {
        Paint::Series(OTHER) | Paint::Muted => theme.muted_foreground,
        Paint::Series(series) => series_color(series, cx),
        Paint::Grid => theme.border.opacity(0.6),
        Paint::Text => theme.foreground,
    }
}

/// The colors on the screen, for a file.
pub fn chart_theme(cx: &App) -> Theme {
    let theme = cx.theme();
    // Files know nothing of what is behind a transparent color.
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
    Theme {
        background: hex(theme.background),
        text: hex(theme.foreground),
        muted: hex(theme.muted_foreground),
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

    fn tooltip(&self, hover: &Hover, cx: &App) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let plot = self.plot.borrow();
        let is_right = hover.at.x > plot.width / 2.;
        let is_low = hover.at.y > plot.height / 2.;
        let has_names = hover.values.len() > 1 || !hover.title.contains(": ");
        let rows = hover.values.iter().map(|value| {
            h_flex()
                .gap_2()
                .child(
                    div()
                        .size_2()
                        .flex_shrink_0()
                        .rounded_xs()
                        .bg(series_color(value.color, cx)),
                )
                .when(has_names, |this| {
                    this.child(
                        div()
                            .max_w(px(220.))
                            .truncate()
                            .text_color(theme.muted_foreground)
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
            .px_2()
            .py_1p5()
            .gap_0p5()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .text_xs()
            .text_color(theme.popover_foreground)
            .child(
                div()
                    .max_w(px(300.))
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(hover.title.clone()),
            )
            .children(rows)
    }
}

impl Render for ChartView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (chart, look, plot) = (self.chart.clone(), self.look, self.plot.clone());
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
                    paint(shape, bounds.origin, window, cx);
                }
                if let Some(hover) = shown {
                    paint_hover(&hover, bounds.origin, window, cx);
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

fn place(point: chart::Point, origin: Point<Pixels>) -> Point<Pixels> {
    origin + gpui_kit::point(px(point.x), px(point.y))
}

fn paint_hover(hover: &Hover, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
    if let Some((from, to)) = hover.line {
        let line = Shape::Line {
            points: vec![from, to],
            paint: Paint::Muted,
            width: 1.,
        };
        paint(&line, origin, window, cx);
    }
    for value in &hover.values {
        if let Some(center) = value.point {
            let dot = Shape::Dot {
                center,
                radius: 4.,
                paint: Paint::Series(value.color),
            };
            paint(&dot, origin, window, cx);
        }
    }
}

fn paint(shape: &Shape, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let at = |point: &chart::Point| place(*point, origin);
    match shape {
        Shape::Line {
            points,
            paint,
            width,
        } => {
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
            let radius = 4_f32.min((to.x - from.x) / 2.).min(to.y - from.y);
            let corner = |yes: bool| px(if yes { radius } else { 0. });
            let corners = Corners {
                top_left: corner(round.0),
                top_right: corner(round.0),
                bottom_left: corner(round.1),
                bottom_right: corner(round.1),
            };
            window.paint_quad(fill(bounds, color(*paint, cx)).corner_radii(corners));
        }
        Shape::Dot {
            center,
            radius,
            paint,
        } => {
            // The ring keeps those apart that overlap.
            for (radius, color) in [
                (radius + 1., cx.theme().background),
                (*radius, color(*paint, cx)),
            ] {
                let corner = at(center) - gpui_kit::point(px(radius), px(radius));
                let bounds = Bounds::new(corner, size(px(radius * 2.), px(radius * 2.)));
                window.paint_quad(fill(bounds, color).corner_radii(px(radius)));
            }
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
                    window.paint_path(line, cx.theme().background);
                }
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
