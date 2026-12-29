//! Shapes on a map: reading them, where they are, and what is under the mouse.
//! Drawing them is the business of the interface.

mod clip;
mod color;
#[cfg(test)]
mod noise_tests;
mod place;
mod sketch;
pub mod tiles;
mod transform;
mod wkb;
mod world;

pub use clip::{clip_line, clip_ring};
pub use color::{Colors, MAX_STEPS, MAX_VALUES, colors};
pub use place::{Bounds, Camera, Place};
pub use sketch::{Drawing, Sketch, sketch};
pub use transform::to_degrees;
pub use world::{BORDERS_SOURCE, borders};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    Point,
    Line,
    Polygon,
    #[default]
    Collection,
}

impl Kind {
    fn of(number: u32) -> Self {
        match number {
            1 | 4 => Self::Point,
            2 | 5 | 8 | 9 | 11 => Self::Line,
            3 | 6 | 10 | 12 | 15..=17 => Self::Polygon,
            _ => Self::Collection,
        }
    }
}

/// One value of a column, whatever its type: all that has to be drawn for it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Geometry {
    pub srid: Option<u32>,
    pub kind: Kind,
    pub points: Vec<Point>,
    pub lines: Vec<Vec<Point>>,
    /// Each with the outer ring first, which goes around the other way than
    /// the holes do. So several of them can be filled in one go.
    pub polygons: Vec<Vec<Vec<Point>>>,
}

impl Geometry {
    /// Reads the text of a `geometry` or `geography` of PostGIS, or of one of
    /// MySQL, which has four bytes with the SRID before it.
    pub fn read(text: &str) -> Result<Self, String> {
        wkb::read_hex(text)
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.lines.is_empty() && self.polygons.is_empty()
    }

    fn add_line(&mut self, line: Vec<Point>) {
        match line[..] {
            [] => {}
            [point] => self.points.push(point),
            _ => self.lines.push(line),
        }
    }

    fn add_polygon(&mut self, mut rings: Vec<Vec<Point>>) {
        // Fewer points have no area.
        if rings.first().is_none_or(|outer| outer.len() < 3) {
            return;
        }
        rings.retain(|ring| ring.len() >= 3);
        for (ix, ring) in rings.iter_mut().enumerate() {
            if (area(ring) > 0.) != (ix == 0) {
                ring.reverse();
            }
        }
        self.polygons.push(rings);
    }

    /// The same at the places where a map has them.
    pub fn at(&self, place: Place) -> Self {
        let line = |line: &Vec<Point>| -> Vec<Point> {
            line.iter().map(|point| place.of(*point)).collect()
        };
        Self {
            srid: self.srid,
            kind: self.kind,
            points: line(&self.points),
            lines: self.lines.iter().map(line).collect(),
            polygons: self
                .polygons
                .iter()
                .map(|rings| rings.iter().map(line).collect())
                .collect(),
        }
    }

    pub fn bounds(&self) -> Option<Bounds> {
        let lines = self.lines.iter().flatten();
        // Holes are inside.
        let rings = self.polygons.iter().filter_map(|rings| rings.first());
        Bounds::of(self.points.iter().chain(lines).chain(rings.flatten()))
    }

    /// Whether this is at a point, or not farther away than `reach`.
    pub fn is_hit(&self, at: Point, reach: f64) -> bool {
        let near = |line: &[Point]| {
            let mut pieces = line.windows(2);
            pieces.any(|piece| distance(at, piece[0], piece[1]) <= reach)
        };
        self.points
            .iter()
            .any(|point| (point.x - at.x).hypot(point.y - at.y) <= reach)
            || self.lines.iter().any(|line| near(line))
            || self.polygons.iter().any(|rings| {
                let inside = rings.iter().filter(|ring| is_inside(at, ring)).count();
                inside % 2 == 1 || rings.iter().any(|ring| near(ring))
            })
    }

    pub fn size(&self) -> usize {
        let lines: usize = self.lines.iter().map(Vec::len).sum();
        let rings: usize = self.polygons.iter().flatten().map(Vec::len).sum();
        self.points.len() + lines + rings
    }
}

/// Twice the area. Above zero if it goes around against the clock, with north
/// up.
fn area(ring: &[Point]) -> f64 {
    let Some(first) = ring.first() else { return 0. };
    // Close to the origin, large coordinates lose nothing.
    let at = |point: &Point| (point.x - first.x, point.y - first.y);
    let next = ring.iter().skip(1).chain([first]);
    ring.iter()
        .zip(next)
        .map(|(a, b)| {
            let ((ax, ay), (bx, by)) = (at(a), at(b));
            ax * by - bx * ay
        })
        .sum()
}

fn distance(at: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length = dx * dx + dy * dy;
    let share = match length > 0. {
        true => (((at.x - a.x) * dx + (at.y - a.y) * dy) / length).clamp(0., 1.),
        false => 0.,
    };
    (a.x + share * dx - at.x).hypot(a.y + share * dy - at.y)
}

fn is_inside(at: Point, ring: &[Point]) -> bool {
    let mut inside = false;
    let Some(mut last) = ring.last().copied() else {
        return false;
    };
    for point in ring {
        if (point.y > at.y) != (last.y > at.y) {
            let share = (at.y - point.y) / (last.y - point.y);
            if at.x < point.x + share * (last.x - point.x) {
                inside = !inside;
            }
        }
        last = *point;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(from: f64, to: f64) -> Vec<Point> {
        [(from, from), (to, from), (to, to), (from, to), (from, from)]
            .map(|(x, y)| Point::new(x, y))
            .to_vec()
    }

    #[test]
    fn finds_what_is_under_the_mouse() {
        let mut shape = Geometry::default();
        shape.add_polygon(vec![square(0., 10.), square(4., 6.)]);
        assert!(shape.is_hit(Point::new(1., 1.), 0.));
        assert!(!shape.is_hit(Point::new(5., 5.), 0.5));
        // The edge of the hole counts.
        assert!(shape.is_hit(Point::new(4.3, 5.), 0.5));
        assert!(!shape.is_hit(Point::new(11., 5.), 0.5));
        let mut line = Geometry::default();
        line.add_line(vec![Point::new(0., 0.), Point::new(10., 0.)]);
        assert!(line.is_hit(Point::new(5., 0.4), 0.5));
        assert!(!line.is_hit(Point::new(11., 0.), 0.5));
    }

    #[test]
    fn holes_go_the_other_way() {
        let mut shape = Geometry::default();
        let mut turned = square(0., 10.);
        turned.reverse();
        shape.add_polygon(vec![turned, square(4., 6.)]);
        let rings = &shape.polygons[0];
        assert!(area(&rings[0]) > 0. && area(&rings[1]) < 0.);
        shape.add_polygon(vec![vec![Point::default(); 2]]);
        assert_eq!(shape.polygons.len(), 1);
    }
}
