//! Puts a chart into a rectangle.

use std::f32::consts::TAU;

use super::{Axis, Chart, ChartKind, Unit, scale};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

fn at(x: f32, y: f32) -> Point {
    Point { x, y }
}

/// Which color of the theme to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paint {
    Series(usize),
    Grid,
    Text,
    Muted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Line {
        points: Vec<Point>,
        paint: Paint,
        width: f32,
    },
    /// Everything inside, a little transparent.
    Area {
        points: Vec<Point>,
        paint: Paint,
        opacity: f32,
    },
    Bar {
        from: Point,
        to: Point,
        paint: Paint,
        /// Corners to round: those at the top, and those at the bottom.
        round: (bool, bool),
    },
    /// With a ring of the background's color around it.
    Dot {
        center: Point,
        radius: f32,
        paint: Paint,
    },
    /// Angles start at the top and go clockwise.
    Slice {
        center: Point,
        radius: f32,
        from: f32,
        to: f32,
        paint: Paint,
    },
    /// `at` is on the left, in the middle, or on the right of the text, and
    /// always halfway up.
    Text {
        at: Point,
        text: String,
        align: Align,
        paint: Paint,
        size: f32,
        bold: bool,
    },
}

/// What to put around the drawing itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub legend: bool,
    /// Names of the axes.
    pub names: bool,
    /// Fewer marks, for many small ones next to each other.
    pub is_small: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            legend: true,
            names: true,
            is_small: false,
        }
    }
}

/// A chart with its place for everything.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plot {
    pub width: f32,
    pub height: f32,
    pub shapes: Vec<Shape>,
    /// Where values are drawn.
    low: Point,
    high: Point,
    x: (f64, f64),
    y: (f64, f64),
}

/// What is under the pointer.
#[derive(Debug, Clone, PartialEq)]
pub struct Hover {
    pub title: String,
    pub values: Vec<HoverValue>,
    /// Where to draw a vertical line, for lines and areas.
    pub line: Option<(Point, Point)>,
    /// Where the tooltip belongs.
    pub at: Point,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HoverValue {
    pub name: String,
    pub color: usize,
    pub text: String,
    /// Where the value is in the drawing.
    pub point: Option<Point>,
}

const SMALL: f32 = 11.;
const BAR: f32 = 24.;
const GAP: f32 = 2.;

/// Nobody measures here, so this rather says too much than too little.
fn width(text: &str, size: f32) -> f32 {
    let units: f32 = text
        .chars()
        .map(|c| match c {
            'i' | 'l' | 'j' | '.' | ',' | ' ' | ':' | '\'' | '|' => 0.32,
            'm' | 'w' | 'M' | 'W' | '%' => 0.9,
            'A'..='Z' => 0.7,
            c if c.is_ascii() => 0.58,
            _ => 1.,
        })
        .sum();
    units * size
}

/// Cut so that it fits, with an ellipsis.
fn fit(text: &str, size: f32, space: f32) -> String {
    let line = text.lines().next().unwrap_or_default();
    if width(line, size) <= space && line.len() == text.len() {
        return text.to_owned();
    }
    let mut out = String::new();
    for c in line.chars() {
        out.push(c);
        if width(&out, size) + size > space {
            break;
        }
    }
    format!("{}…", out.trim_end())
}

impl Plot {
    pub fn new(chart: &Chart, width: f32, height: f32, look: Look) -> Self {
        let mut plot = Self {
            width,
            height,
            ..Self::default()
        };
        if width < 60. || height < 40. || chart.is_empty() {
            return plot;
        }
        let top = match look.legend && chart.series.len() > 1 && chart.kind != ChartKind::Pie {
            true => plot.legend(chart) + 8.,
            false => 8.,
        };
        match chart.kind {
            ChartKind::Pie => plot.pie(chart),
            _ => plot.axes(chart, top, look),
        }
        plot
    }

    fn text(&mut self, point: Point, text: String, align: Align, paint: Paint) {
        self.shapes.push(Shape::Text {
            at: point,
            text,
            align,
            paint,
            size: SMALL,
            bold: false,
        });
    }

    /// Rows with the name of each series. Returns how high they are.
    fn legend(&mut self, chart: &Chart) -> f32 {
        const ROW: f32 = 18.;
        let (mut x, mut y) = (0., ROW / 2.);
        for series in &chart.series {
            let name = fit(&series.name, SMALL, 200.);
            let space = 14. + width(&name, SMALL) + 14.;
            if x > 0. && x + space > self.width {
                (x, y) = (0., y + ROW);
            }
            self.shapes.push(Shape::Bar {
                from: at(x, y - 5.),
                to: at(x + 10., y + 5.),
                paint: Paint::Series(series.color),
                round: (true, true),
            });
            self.text(at(x + 14., y), name, Align::Left, Paint::Text);
            x += space;
        }
        y + ROW / 2.
    }

    fn axes(&mut self, chart: &Chart, top: f32, look: Look) {
        let stacks = Stacks::new(chart);
        let (low, high) = chart.range.unwrap_or_else(|| stacks.range(chart));
        let left_name = look.names && !chart.y_name.is_empty();
        let below = 20. + if look.names { 18. } else { 0. };
        let top = top + if left_name { 18. } else { 0. };
        let bottom = (self.height - below).max(top + 10.);
        let count = ((bottom - top) / if look.is_small { 34. } else { 48. }).max(1.) as usize;
        let (mut marks, step) = chart.unit.marks(low, high, count.clamp(1, 10));
        if let Some((low, high)) = chart.range {
            marks.retain(|mark| (low..=high).contains(mark));
        }
        let labels: Vec<_> = marks
            .iter()
            .map(|mark| chart.unit.mark(*mark, step))
            .collect();
        let widest = labels
            .iter()
            .map(|label| width(label, SMALL))
            .fold(0., f32::max);
        let left = widest + 8.;
        let right = self.width - 8.;
        self.low = at(left, bottom);
        self.high = at(right, top);
        self.y = match chart.range {
            Some(range) => range,
            None => (
                marks.first().copied().unwrap_or(low),
                marks.last().copied().unwrap_or(high),
            ),
        };
        if left_name {
            let name = fit(&chart.y_name, SMALL, self.width);
            self.text(at(0., top - 16.), name, Align::Left, Paint::Muted);
        }
        for (mark, label) in marks.iter().zip(labels) {
            let y = self.y(*mark);
            self.shapes.push(Shape::Line {
                points: vec![at(left, y), at(right, y)],
                paint: match *mark == 0. {
                    true => Paint::Muted,
                    false => Paint::Grid,
                },
                width: 1.,
            });
            self.text(at(left - 6., y), label, Align::Right, Paint::Muted);
        }
        self.x = x_range(chart);
        self.x_marks(chart, bottom);
        if look.names {
            let name = fit(&chart.x_name, SMALL, right - left);
            let middle = (left + right) / 2.;
            self.text(
                at(middle, self.height - 8.),
                name,
                Align::Center,
                Paint::Muted,
            );
        }
        match chart.kind {
            ChartKind::Bar => self.bars(chart, &stacks),
            ChartKind::Scatter => self.dots(chart),
            _ => self.lines(chart, &stacks),
        }
    }

    fn x(&self, value: f64) -> f32 {
        let share = (value - self.x.0) / (self.x.1 - self.x.0);
        self.low.x + share as f32 * (self.high.x - self.low.x)
    }

    fn y(&self, value: f64) -> f32 {
        let share = (value - self.y.0) / (self.y.1 - self.y.0);
        // Values outside of a fixed range stay in the picture.
        self.low.y + share.clamp(0., 1.) as f32 * (self.high.y - self.low.y)
    }

    fn x_marks(&mut self, chart: &Chart, bottom: f32) {
        let span = self.high.x - self.low.x;
        let y = bottom + 12.;
        let marks = match &chart.axis {
            Axis::Names(names) => {
                let band = span / names.len().max(1) as f32;
                let widest = names
                    .iter()
                    .map(|name| width(name, SMALL))
                    .fold(0., f32::max);
                // Short pieces of a name are of no use, so some are left out.
                let space = widest.min(56.) + 8.;
                let step = (space / band).ceil().max(1.) as usize;
                let names = names.iter().enumerate().step_by(step);
                let space = band * step as f32 - 6.;
                let names = names.map(|(ix, name)| (ix as f64, fit(name, SMALL, space)));
                names.collect()
            }
            Axis::Time => scale::time_marks(self.x.0, self.x.1, (span / 80.) as usize),
            Axis::Number => {
                let count = (span / 70.).max(1.) as usize;
                let (mut marks, step) = scale::marks(self.x.0, self.x.1, count);
                marks.retain(|mark| (self.x.0..=self.x.1).contains(mark));
                let marks = marks.into_iter();
                marks
                    .map(|mark| (mark, Unit::Plain.mark(mark, step)))
                    .collect()
            }
        };
        let mut end = f32::MIN;
        for (mark, name) in marks {
            let half = width(&name, SMALL) / 2.;
            let x = self.x(mark).min(self.width - half).max(half);
            if x - half < end + 6. {
                continue;
            }
            end = x + half;
            self.text(at(x, y), name, Align::Center, Paint::Muted);
        }
    }

    fn bars(&mut self, chart: &Chart, stacks: &Stacks) {
        let Axis::Names(names) = &chart.axis else {
            return;
        };
        let band = (self.high.x - self.low.x) / names.len().max(1) as f32;
        let beside = if chart.stacked { 1 } else { chart.series.len() };
        let room = band * 0.8 / beside as f32;
        let gap = if room > 4. { GAP } else { 0. };
        let bar = (room - gap).clamp(0.5, BAR);
        let all = (bar + gap) * beside as f32 - gap;
        for (number, series) in chart.series.iter().enumerate() {
            for (place, (x, value)) in series.points.iter().enumerate() {
                let Some(value) = value else {
                    continue;
                };
                let beside = if chart.stacked { 0 } else { number };
                let left = self.x(*x) - all / 2. + (bar + gap) * beside as f32;
                let (from, to) = match chart.stacked {
                    true => stacks.ends[number][place],
                    false => (0., *value),
                };
                let (mut top, mut bottom) = (self.y(from.max(to)), self.y(from.min(to)));
                let is_end = !chart.stacked || stacks.is_last(chart, number, place);
                if chart.stacked && from != 0. && bottom - top > GAP + 1. {
                    // Between two of them the background shows.
                    match *value >= 0. {
                        true => bottom -= GAP,
                        false => top += GAP,
                    }
                }
                if bottom - top < 0.5 && *value != 0. {
                    top = bottom - 0.5;
                }
                self.shapes.push(Shape::Bar {
                    from: at(left, top),
                    to: at(left + bar, bottom),
                    paint: Paint::Series(series.color),
                    round: (is_end && *value > 0., is_end && *value < 0.),
                });
            }
        }
    }

    fn lines(&mut self, chart: &Chart, stacks: &Stacks) {
        let mut lines = Vec::new();
        for (number, series) in chart.series.iter().enumerate() {
            let paint = Paint::Series(series.color);
            let mut pieces: Vec<Vec<(Point, Point)>> = vec![Vec::new()];
            for (place, (x, value)) in series.points.iter().enumerate() {
                let ends = match (value, chart.stacked) {
                    (Some(_), true) => Some(stacks.ends[number][place]),
                    (Some(value), false) => Some((0., *value)),
                    (None, _) => None,
                };
                match ends {
                    Some((from, to)) => {
                        let x = self.x(*x);
                        let piece = pieces.last_mut().expect("there is always one");
                        piece.push((at(x, self.y(to)), at(x, self.y(from))));
                    }
                    None => pieces.push(Vec::new()),
                }
            }
            for piece in pieces.into_iter().filter(|piece| !piece.is_empty()) {
                let line: Vec<_> = piece.iter().map(|(top, _)| *top).collect();
                if let [only] = line.as_slice() {
                    lines.push(Shape::Dot {
                        center: *only,
                        radius: 3.,
                        paint,
                    });
                    continue;
                }
                if chart.kind == ChartKind::Area {
                    let below = piece.iter().rev().map(|(_, bottom)| *bottom);
                    self.shapes.push(Shape::Area {
                        points: line.iter().copied().chain(below).collect(),
                        paint,
                        opacity: if chart.stacked { 0.35 } else { 0.12 },
                    });
                }
                lines.push(Shape::Line {
                    points: line,
                    paint,
                    width: 2.,
                });
            }
        }
        self.shapes.extend(lines);
    }

    fn dots(&mut self, chart: &Chart) {
        let count: usize = chart.series.iter().map(|series| series.points.len()).sum();
        let radius = if count > 1000 { 2.5 } else { 4. };
        for series in &chart.series {
            for (x, value) in &series.points {
                if let Some(value) = value {
                    let center = at(self.x(*x), self.y(*value));
                    self.shapes.push(Shape::Dot {
                        center,
                        radius,
                        paint: Paint::Series(series.color),
                    });
                }
            }
        }
    }

    fn pie(&mut self, chart: &Chart) {
        let slices = Slices::new(chart);
        // The names with their numbers are to the right, or below.
        let is_wide = self.width > self.height * 1.2;
        let rows = slices.all.len() as f32 * 20.;
        let (center, radius) = match is_wide {
            true => {
                let radius = (self.height / 2. - 8.).min(self.width * 0.3);
                (at(self.width * 0.35, self.height / 2.), radius)
            }
            false => {
                let radius = ((self.height - rows) / 2. - 12.).min(self.width / 2. - 8.);
                (at(self.width / 2., radius.max(10.) + 8.), radius)
            }
        };
        let radius = radius.max(10.);
        let mut row = match is_wide {
            true => at(
                center.x + radius + 32.,
                (self.height - rows).max(0.) / 2. + 10.,
            ),
            false => at(8., center.y + radius + 22.),
        };
        for slice in &slices.all {
            let paint = Paint::Series(slice.color);
            self.shapes.push(Shape::Slice {
                center,
                radius,
                from: slice.from,
                to: slice.to,
                paint,
            });
            if self.width < 160. {
                continue;
            }
            self.shapes.push(Shape::Bar {
                from: at(row.x, row.y - 5.),
                to: at(row.x + 10., row.y + 5.),
                paint,
                round: (true, true),
            });
            let share = format!("{:.1}%", slice.share * 100.);
            let value = format!("{} · {share}", chart.unit.exact(slice.value));
            let space = self.width - row.x - 20. - width(&value, SMALL) - 12.;
            let name = fit(&slice.name, SMALL, space.clamp(30., 220.));
            let end = row.x + 16. + width(&name, SMALL) + 10.;
            self.text(at(row.x + 16., row.y), name, Align::Left, Paint::Text);
            self.text(at(end, row.y), value, Align::Left, Paint::Muted);
            row.y += 20.;
        }
        (self.low, self.high) = (center, at(radius, radius));
    }

    /// What to tell about a place in the drawing. `chart` is the one it was
    /// made from.
    pub fn hover(&self, chart: &Chart, x: f32, y: f32) -> Option<Hover> {
        if self.shapes.is_empty() {
            return None;
        }
        if chart.kind == ChartKind::Pie {
            return self.hover_slice(chart, x, y);
        }
        let is_inside = (self.low.x - 4. ..=self.high.x + 4.).contains(&x)
            && (self.high.y - 4. ..=self.low.y + 4.).contains(&y);
        if !is_inside {
            return None;
        }
        if chart.kind == ChartKind::Scatter {
            return self.hover_dot(chart, x, y);
        }
        // The closest place that any of them has a value at.
        let distance = |place: f64| (self.x(place) - x).abs();
        let near = |series: &super::Series| {
            let wanted = self.x.0
                + f64::from((x - self.low.x) / (self.high.x - self.low.x)) * (self.x.1 - self.x.0);
            let after = series.points.partition_point(|(place, _)| *place < wanted);
            let around = after.saturating_sub(1)..(after + 1).min(series.points.len());
            let places = around.map(|ix| series.points[ix].0);
            places.min_by(|a, b| distance(*a).total_cmp(&distance(*b)))
        };
        let places = chart.series.iter().filter_map(near);
        let place = places.min_by(|a, b| distance(*a).total_cmp(&distance(*b)))?;
        let stacks = Stacks::new(chart);
        let mut values = Vec::new();
        for (number, series) in chart.series.iter().enumerate() {
            let ix = series.points.partition_point(|(other, _)| *other < place);
            let found = series.points.get(ix).filter(|(other, _)| *other == place);
            let Some((_, Some(value))) = found else {
                continue;
            };
            let end = if chart.stacked {
                stacks.ends[number][ix].1
            } else {
                *value
            };
            values.push(HoverValue {
                name: series.name.clone(),
                color: series.color,
                text: chart.unit.exact(*value),
                point: (chart.kind != ChartKind::Bar).then(|| at(self.x(place), self.y(end))),
            });
        }
        let line = self.x(place);
        Some(Hover {
            title: place_name(chart, place),
            values,
            line: (chart.kind != ChartKind::Bar)
                .then(|| (at(line, self.high.y), at(line, self.low.y))),
            at: at(line, y),
        })
    }

    fn hover_dot(&self, chart: &Chart, x: f32, y: f32) -> Option<Hover> {
        let mut best: Option<(f32, &super::Series, f64, f64)> = None;
        for series in &chart.series {
            for (place, value) in &series.points {
                let Some(value) = value else {
                    continue;
                };
                let (dx, dy) = (self.x(*place) - x, self.y(*value) - y);
                let distance = dx * dx + dy * dy;
                if distance < 400. && best.is_none_or(|best| distance < best.0) {
                    best = Some((distance, series, *place, *value));
                }
            }
        }
        let (_, series, place, value) = best?;
        let point = at(self.x(place), self.y(value));
        Some(Hover {
            title: format!("{}: {}", chart.x_name, place_name(chart, place)),
            values: vec![HoverValue {
                name: series.name.clone(),
                color: series.color,
                text: chart.unit.exact(value),
                point: Some(point),
            }],
            line: None,
            at: point,
        })
    }

    fn hover_slice(&self, chart: &Chart, x: f32, y: f32) -> Option<Hover> {
        let (dx, dy) = (x - self.low.x, y - self.low.y);
        if dx * dx + dy * dy > self.high.x * self.high.x {
            return None;
        }
        let angle = dx.atan2(-dy).rem_euclid(TAU);
        let slices = Slices::new(chart);
        let slice = slices.all.iter().find(|slice| angle < slice.to)?;
        Some(Hover {
            title: slice.name.clone(),
            values: vec![HoverValue {
                name: format!("{:.1}%", slice.share * 100.),
                color: slice.color,
                text: chart.unit.exact(slice.value),
                point: None,
            }],
            line: None,
            at: at(x, y),
        })
    }
}

fn place_name(chart: &Chart, place: f64) -> String {
    match &chart.axis {
        Axis::Names(names) => names.get(place as usize).cloned().unwrap_or_default(),
        Axis::Time => scale::time_name(place),
        Axis::Number => Unit::Plain.exact(place),
    }
}

fn x_range(chart: &Chart) -> (f64, f64) {
    if let Axis::Names(names) = &chart.axis {
        return (-0.5, names.len().max(1) as f64 - 0.5);
    }
    let places = || {
        let points = chart.series.iter().flat_map(|series| &series.points);
        points.map(|(place, _)| *place)
    };
    let low = places().fold(f64::INFINITY, f64::min);
    let high = places().fold(f64::NEG_INFINITY, f64::max);
    if low == high {
        return (low - 1., high + 1.);
    }
    // Dots at the edge would be cut in half.
    let edge = match chart.kind {
        ChartKind::Scatter => (high - low) * 0.02,
        _ => 0.,
    };
    (low - edge, high + edge)
}

/// Where each value of a stack starts and ends.
struct Stacks {
    ends: Vec<Vec<(f64, f64)>>,
}

impl Stacks {
    fn new(chart: &Chart) -> Self {
        if !chart.stacked {
            return Self { ends: Vec::new() };
        }
        // Up and down from zero, by the place on the axis.
        let mut sums: std::collections::HashMap<u64, (f64, f64)> = Default::default();
        let ends = chart.series.iter().map(|series| {
            let points = series.points.iter().map(|(place, value)| {
                let sum = sums.entry(place.to_bits()).or_default();
                let value = value.unwrap_or_default();
                let side = if value >= 0. { &mut sum.0 } else { &mut sum.1 };
                let from = *side;
                *side += value;
                (from, *side)
            });
            points.collect()
        });
        Self {
            ends: ends.collect(),
        }
    }

    /// Whether nothing is stacked on top of this one.
    fn is_last(&self, chart: &Chart, number: usize, place: usize) -> bool {
        let is_up = |number: usize| {
            let value = chart.series[number].points[place].1;
            value.filter(|value| *value != 0.).map(|value| value > 0.)
        };
        let own = is_up(number);
        (number + 1..chart.series.len()).all(|other| is_up(other) != own)
    }

    fn range(&self, chart: &Chart) -> (f64, f64) {
        let values: Vec<f64> = match chart.stacked {
            true => self.ends.iter().flatten().map(|(_, to)| *to).collect(),
            false => {
                let points = chart.series.iter().flat_map(|series| &series.points);
                points.filter_map(|(_, value)| *value).collect()
            }
        };
        let mut low = values.iter().copied().fold(f64::INFINITY, f64::min);
        let mut high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        // The length of a bar only means something from zero on. Lines may
        // leave it out if that would press them flat.
        let needs_zero = chart.from_zero
            || matches!(chart.kind, ChartKind::Bar | ChartKind::Area)
            || (low >= 0. && low <= high * 0.5)
            || (high <= 0. && high >= low * 0.5);
        if needs_zero {
            (low, high) = (low.min(0.), high.max(0.));
        }
        if low == high {
            return match low {
                0. => (0., 1.),
                same => (same - same.abs() * 0.1, same + same.abs() * 0.1),
            };
        }
        (low, high)
    }
}

struct Slice {
    name: String,
    color: usize,
    value: f64,
    share: f64,
    from: f32,
    to: f32,
}

struct Slices {
    all: Vec<Slice>,
}

impl Slices {
    fn new(chart: &Chart) -> Self {
        let (Some(series), Axis::Names(names)) = (chart.series.first(), &chart.axis) else {
            return Self { all: Vec::new() };
        };
        let values = series
            .points
            .iter()
            .map(|(_, value)| value.unwrap_or_default().max(0.));
        let sum: f64 = values.clone().sum();
        let mut angle = 0.;
        let all = values.zip(names).enumerate().map(|(ix, (value, name))| {
            let share = value / sum.max(f64::MIN_POSITIVE);
            let from = angle;
            angle += share as f32 * TAU;
            Slice {
                name: name.clone(),
                color: match name.as_str() {
                    "Other" if ix + 1 == names.len() => super::OTHER,
                    _ => ix,
                },
                value,
                share,
                from,
                to: angle,
            }
        });
        Self { all: all.collect() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chart::Series;

    fn chart(kind: ChartKind, series: &[&[f64]]) -> Chart {
        let points = |values: &[f64]| {
            let values = values.iter().enumerate();
            values
                .map(|(ix, value)| (ix as f64, Some(*value)))
                .collect()
        };
        let series = series.iter().enumerate().map(|(ix, values)| Series {
            name: format!("s{ix}"),
            color: ix,
            points: points(values),
        });
        let series: Vec<_> = series.collect();
        let names = (0..series[0].points.len())
            .map(|ix| format!("n{ix}"))
            .collect();
        Chart {
            kind,
            axis: match kind {
                ChartKind::Bar | ChartKind::Pie => Axis::Names(names),
                _ => Axis::Number,
            },
            series,
            ..Chart::default()
        }
    }

    fn bars(plot: &Plot) -> Vec<(f32, f32)> {
        let bars = plot.shapes.iter().filter_map(|shape| match shape {
            Shape::Bar { from, to, .. } if to.x - from.x != 10. => Some((from.y, to.y)),
            _ => None,
        });
        bars.collect()
    }

    #[test]
    fn everything_stays_inside() {
        for kind in ChartKind::ALL {
            for (width, height) in [(900., 500.), (240., 120.), (70., 45.), (300., 900.)] {
                let chart = chart(kind, &[&[5., -3., 1e9], &[2., 0., 4.]]);
                let plot = Plot::new(&chart, width, height, Look::default());
                for shape in &plot.shapes {
                    let points: Vec<Point> = match shape {
                        Shape::Line { points, .. } | Shape::Area { points, .. } => points.clone(),
                        Shape::Bar { from, to, .. } => vec![*from, *to],
                        Shape::Dot { center, .. } => vec![*center],
                        Shape::Slice { center, radius, .. } => {
                            vec![at(center.x - radius, 0.), at(center.x + radius, 0.)]
                        }
                        Shape::Text { .. } => continue,
                    };
                    for point in points {
                        assert!(point.x.is_finite() && point.y.is_finite());
                        assert!((-1. ..=width + 1.).contains(&point.x), "{kind:?} {shape:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn stacks_add_up() {
        let mut stacked = chart(ChartKind::Bar, &[&[1., 2.], &[3., 2.]]);
        stacked.stacked = true;
        let plot = Plot::new(&stacked, 400., 300., Look::default());
        let all = bars(&plot);
        // The second one stands on the first, with a gap.
        assert_eq!(all.len(), 4);
        assert!((all[0].0 - GAP - all[2].1).abs() < 0.01, "{all:?}");
        assert_eq!(all[2].0, all[3].0);
        let hover = plot.hover(&stacked, 150., 150.).unwrap();
        assert_eq!(
            (hover.title.as_str(), hover.values[1].text.as_str()),
            ("n0", "3")
        );
    }

    #[test]
    fn hovers_the_closest() {
        let line = chart(ChartKind::Line, &[&[1., 2., 3.], &[4., 5., 6.]]);
        let plot = Plot::new(&line, 500., 300., Look::default());
        let hover = plot.hover(&line, plot.x(1.) + 20., 150.).unwrap();
        assert_eq!(hover.title, "1");
        assert_eq!(hover.values.len(), 2);
        assert_eq!(hover.values[1].text, "5");
        assert!(hover.line.is_some());
        assert_eq!(plot.hover(&line, 499., 299.), None);

        let pie = chart(ChartKind::Pie, &[&[1., 3.]]);
        let plot = Plot::new(&pie, 500., 300., Look::default());
        let hover = plot
            .hover(&pie, plot.low.x + 10., plot.low.y - 10.)
            .unwrap();
        assert_eq!(
            (hover.title.as_str(), hover.values[0].name.as_str()),
            ("n0", "25.0%")
        );
        let dots = chart(ChartKind::Scatter, &[&[1., 3.]]);
        let plot = Plot::new(&dots, 500., 300., Look::default());
        let hover = plot.hover(&dots, plot.x(1.), plot.y(3.)).unwrap();
        assert_eq!(hover.values[0].text, "3");
    }

    #[test]
    fn a_gap_breaks_the_line() {
        let mut line = chart(ChartKind::Line, &[&[1., 2., 3., 4.]]);
        line.series[0].points[1].1 = None;
        let plot = Plot::new(&line, 500., 300., Look::default());
        let is_series = |shape: &&Shape| {
            matches!(
                shape,
                Shape::Line {
                    paint: Paint::Series(0),
                    ..
                }
            )
        };
        assert_eq!(plot.shapes.iter().filter(is_series).count(), 1);
        assert_eq!(
            plot.shapes
                .iter()
                .filter(|shape| matches!(shape, Shape::Dot { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn cuts_long_names() {
        assert_eq!(fit("short", SMALL, 100.), "short");
        let cut = fit("a very long name that nobody can read", SMALL, 60.);
        assert!(cut.ends_with('…') && width(&cut, SMALL) < 75., "{cut}");
        assert_eq!(fit("two\nlines", SMALL, 200.), "two…");
    }
}
