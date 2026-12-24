use serde::{Deserialize, Serialize};

/// A place in a diagram, in pixels at full size, with y pointing down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn at(point: Point, size: Size) -> Self {
        Self::new(point.x, point.y, size.width, size.height)
    }

    /// With these two in opposite corners.
    pub fn between(a: Point, b: Point) -> Self {
        Self::new(
            a.x.min(b.x),
            a.y.min(b.y),
            (a.x - b.x).abs(),
            (a.y - b.y).abs(),
        )
    }

    /// Around all of them.
    pub fn around(all: impl IntoIterator<Item = Self>) -> Option<Self> {
        all.into_iter().reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Self::new(
                x,
                y,
                a.right().max(b.right()) - x,
                a.bottom().max(b.bottom()) - y,
            )
        })
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn middle(&self) -> Point {
        Point::new(self.x + self.width / 2., self.y + self.height / 2.)
    }

    /// Larger on every side.
    pub fn grown(self, by: f32) -> Self {
        Self::new(
            self.x - by,
            self.y - by,
            self.width + by * 2.,
            self.height + by * 2.,
        )
    }

    /// Whether they share more than an edge.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    pub fn has(&self, point: Point) -> bool {
        (self.x..=self.right()).contains(&point.x) && (self.y..=self.bottom()).contains(&point.y)
    }
}

/// Which part of a drawing is on the screen, and how large.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    /// What is in the middle of the screen.
    pub center: Point,
    /// How many pixels of the screen one of the drawing takes.
    pub scale: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            center: Point::default(),
            scale: 1.,
        }
    }
}

/// All places on the screen count from its middle.
impl Camera {
    /// Shows all of it, with some space around, but never larger than `max`.
    pub fn fit(all: Rect, screen: Size, max: f32) -> Self {
        let space = |size: f32| (size - 48.).max(size * 0.5).max(1.);
        let across = space(screen.width) / all.width.max(1.);
        let down = space(screen.height) / all.height.max(1.);
        Self {
            center: all.middle(),
            scale: across.min(down).min(max),
        }
    }

    pub fn to_screen(self, point: Point) -> Point {
        Point::new(
            (point.x - self.center.x) * self.scale,
            (point.y - self.center.y) * self.scale,
        )
    }

    pub fn to_drawing(self, point: Point) -> Point {
        Point::new(
            point.x / self.scale + self.center.x,
            point.y / self.scale + self.center.y,
        )
    }

    /// After the drawing was pulled this far on the screen.
    pub fn moved(self, x: f32, y: f32) -> Self {
        let center = Point::new(
            self.center.x - x / self.scale,
            self.center.y - y / self.scale,
        );
        Self { center, ..self }
    }

    /// What is at this place of the screen stays there.
    pub fn zoomed(self, by: f32, at: Point, min: f32, max: f32) -> Self {
        let scale = (self.scale * by).clamp(min, max);
        let fixed = self.to_drawing(at);
        Self {
            center: Point::new(fixed.x - at.x / scale, fixed.y - at.y / scale),
            scale,
        }
    }

    /// The part of the drawing that is on the screen.
    pub fn seen(self, screen: Size) -> Rect {
        let (width, height) = (screen.width / self.scale, screen.height / self.scale);
        Rect::new(
            self.center.x - width / 2.,
            self.center.y - height / 2.,
            width,
            height,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_under_the_pointer_stays() {
        let screen = Size {
            width: 800.,
            height: 600.,
        };
        let all = Rect::new(100., 200., 3000., 900.);
        let camera = Camera::fit(all, screen, 1.);
        assert_eq!(camera.center, all.middle());
        let seen = camera.seen(screen);
        assert!(seen.x < all.x && seen.right() > all.right());
        let at = Point::new(120., -80.);
        let (before, after) = (
            camera.to_drawing(at),
            camera.zoomed(3., at, 0.01, 4.).to_drawing(at),
        );
        assert!((before.x - after.x).abs() < 0.01 && (before.y - after.y).abs() < 0.01);
        let moved = camera.moved(5., 7.).to_screen(before);
        assert!((moved.x - 125.).abs() < 0.01 && (moved.y + 73.).abs() < 0.01);
        assert_eq!(Camera::fit(Rect::default(), screen, 1.).scale, 1.);
    }
}
