use super::Point;

/// Half the way around the earth at the equator, in the meters of EPSG:3857.
const HALF: f64 = 20_037_508.342_789_244;
/// Farther north, the map would never end.
const MAX_LATITUDE: f64 = 85.051_128_779_806_59;

/// Where the numbers of a shape are on the map. The whole world goes from 0
/// to 1 in both directions, with north at 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Longitude and latitude, as in EPSG:4326.
    Degrees,
    /// Meters, as in EPSG:3857.
    Meters,
    /// Nobody knows where on earth. Only north is up.
    Plain,
}

impl Place {
    /// `None` for one that the server has to transform.
    pub fn of_srid(srid: Option<u32>) -> Option<Self> {
        match srid {
            Some(4326) => Some(Self::Degrees),
            Some(3857 | 900_913) => Some(Self::Meters),
            None => Some(Self::Plain),
            Some(_) => None,
        }
    }

    pub fn of(self, point: Point) -> Point {
        match self {
            Self::Degrees => {
                let latitude = point.y.clamp(-MAX_LATITUDE, MAX_LATITUDE).to_radians();
                let y = latitude.tan().asinh() / std::f64::consts::PI;
                Point::new(point.x / 360. + 0.5, 0.5 - y / 2.)
            }
            Self::Meters => Point::new(point.x / HALF / 2. + 0.5, 0.5 - point.y / HALF / 2.),
            Self::Plain => Point::new(point.x, -point.y),
        }
    }

    pub fn back(self, point: Point) -> Point {
        match self {
            Self::Degrees => {
                let y = (0.5 - point.y) * 2. * std::f64::consts::PI;
                Point::new((point.x - 0.5) * 360., y.sinh().atan().to_degrees())
            }
            Self::Meters => Point::new((point.x - 0.5) * 2. * HALF, (0.5 - point.y) * 2. * HALF),
            Self::Plain => Point::new(point.x, -point.y),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub min: Point,
    pub max: Point,
}

impl Bounds {
    pub fn of<'a>(points: impl IntoIterator<Item = &'a Point>) -> Option<Self> {
        let mut points = points.into_iter();
        let first = *points.next()?;
        let start = Self {
            min: first,
            max: first,
        };
        Some(points.fold(start, |all, point| Self {
            min: Point::new(all.min.x.min(point.x), all.min.y.min(point.y)),
            max: Point::new(all.max.x.max(point.x), all.max.y.max(point.y)),
        }))
    }

    pub fn with(self, other: Self) -> Self {
        Self {
            min: Point::new(self.min.x.min(other.min.x), self.min.y.min(other.min.y)),
            max: Point::new(self.max.x.max(other.max.x), self.max.y.max(other.max.y)),
        }
    }

    pub fn touches(&self, other: &Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
    }

    pub fn holds(&self, other: &Self) -> bool {
        self.has(other.min) && self.has(other.max)
    }

    /// Larger on every side.
    pub fn grown(self, by: f64) -> Self {
        Self {
            min: Point::new(self.min.x - by, self.min.y - by),
            max: Point::new(self.max.x + by, self.max.y + by),
        }
    }

    pub fn has(&self, point: Point) -> bool {
        self.touches(&Self {
            min: point,
            max: point,
        })
    }
}

/// Which part of the map is on the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub center: Point,
    /// How many pixels one unit of the map takes.
    pub scale: f64,
}

impl Camera {
    /// Shows all of it, with some space around, but never closer than `max`.
    pub fn fit(bounds: Bounds, width: f64, height: f64, max: f64) -> Self {
        let (min, max_point) = (bounds.min, bounds.max);
        let across = (width * 0.88).max(1.) / (max_point.x - min.x);
        let down = (height * 0.88).max(1.) / (max_point.y - min.y);
        // A single point has no size.
        let scale = across.min(down).min(max);
        Self {
            center: Point::new((min.x + max_point.x) / 2., (min.y + max_point.y) / 2.),
            scale: if scale.is_finite() && scale > 0. {
                scale
            } else {
                1.
            },
        }
    }

    /// From the middle of the screen.
    pub fn to_screen(self, point: Point) -> Point {
        Point::new(
            (point.x - self.center.x) * self.scale,
            (point.y - self.center.y) * self.scale,
        )
    }

    pub fn to_map(self, point: Point) -> Point {
        Point::new(
            point.x / self.scale + self.center.x,
            point.y / self.scale + self.center.y,
        )
    }

    pub fn moved(self, x: f64, y: f64) -> Self {
        Self {
            center: Point::new(
                self.center.x - x / self.scale,
                self.center.y - y / self.scale,
            ),
            ..self
        }
    }

    /// What is at this place of the screen stays there.
    pub fn zoomed(self, by: f64, at: Point, min: f64, max: f64) -> Self {
        let scale = (self.scale * by).clamp(min, max);
        let fixed = self.to_map(at);
        Self {
            center: Point::new(fixed.x - at.x / scale, fixed.y - at.y / scale),
            scale,
        }
    }

    pub fn seen(self, width: f64, height: f64) -> Bounds {
        Bounds {
            min: self.to_map(Point::new(-width / 2., -height / 2.)),
            max: self.to_map(Point::new(width / 2., height / 2.)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9
    }

    #[test]
    fn degrees_and_meters_meet() {
        // ST_Transform('SRID=4326;POINT(16.3725 48.2083)', 3857)
        let degrees = Place::Degrees.of(Point::new(16.3725, 48.2083));
        let meters = Place::Meters.of(Point::new(1_822_578.363_012_871_5, 6_141_578.758_299_435_5));
        assert!(
            (degrees.x - meters.x).abs() < 1e-9,
            "{degrees:?} {meters:?}"
        );
        assert!(
            (degrees.y - meters.y).abs() < 1e-7,
            "{degrees:?} {meters:?}"
        );
        assert!(near(
            Place::Degrees.of(Point::new(0., 0.)),
            Point::new(0.5, 0.5)
        ));
        for place in [Place::Degrees, Place::Meters, Place::Plain] {
            let point = Point::new(12.5, -33.25);
            let there = place.back(place.of(point));
            assert!((there.x - point.x).abs() < 1e-6 && (there.y - point.y).abs() < 1e-6);
        }
        // The poles are at the edges, not nowhere.
        assert!(Place::Degrees.of(Point::new(0., 90.)).y.abs() < 1e-9);
    }

    #[test]
    fn the_place_under_the_mouse_stays() {
        let camera = Camera::fit(
            Bounds {
                min: Point::new(0.4, 0.4),
                max: Point::new(0.6, 0.5),
            },
            800.,
            600.,
            1e9,
        );
        let at = Point::new(120., -80.);
        let zoomed = camera.zoomed(3., at, 1., 1e9);
        assert!(near(camera.to_map(at), zoomed.to_map(at)));
        assert!(near(
            camera.moved(5., 7.).to_screen(camera.to_map(at)),
            Point::new(125., -73.)
        ));
        let point = Point::new(0.5, 0.5);
        let one = Camera::fit(
            Bounds {
                min: point,
                max: point,
            },
            800.,
            600.,
            1000.,
        );
        assert_eq!((one.center, one.scale), (point, 1000.));
    }
}
