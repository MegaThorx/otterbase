use super::{Bounds, Geometry, Point};

/// Shapes with only as many points as can be told apart at some scale, so
/// that thousands of them can be drawn again and again.
#[derive(Debug, Default)]
pub struct Sketch {
    /// As many as there are shapes, in the same order. `None` for one that
    /// has no place.
    pub drawings: Vec<Option<Drawing>>,
    /// The pixels for each unit of the map that this is good for.
    pub scale: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Drawing {
    pub bounds: Bounds,
    pub shape: Geometry,
}

impl Sketch {
    /// The shape at a point, or not farther away than `reach`. Where several
    /// are, points win over lines and small shapes over large ones, as they
    /// couldn't be reached otherwise.
    pub fn at(&self, point: Point, reach: f64) -> Option<usize> {
        let drawings = self.drawings.iter().enumerate();
        let hit = drawings.filter_map(|(ix, drawing)| {
            let drawing = drawing.as_ref()?;
            let is_near = drawing.bounds.grown(reach).has(point);
            (is_near && drawing.shape.is_hit(point, reach)).then_some((ix, drawing))
        });
        let rank = |(ix, drawing): &(usize, &Drawing)| {
            let bounds = drawing.bounds;
            let area = (bounds.max.x - bounds.min.x) * (bounds.max.y - bounds.min.y);
            let kind = match (&drawing.shape.points[..], &drawing.shape.polygons[..]) {
                ([_, ..], []) => 0,
                (_, []) => 1,
                _ => 2,
            };
            // Those drawn later are on top.
            (kind, area, std::cmp::Reverse(*ix))
        };
        hit.min_by(|a, b| {
            let (a, b) = (rank(a), rank(b));
            a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2))
        })
        .map(|(ix, _)| ix)
    }
}

/// Leaves out what is less than half a pixel. `shapes` are at their places on
/// the map already. Gives up once `is_stopped` says so.
pub fn sketch(
    shapes: &[Option<Geometry>],
    scale: f64,
    is_stopped: impl Fn() -> bool,
) -> Option<Sketch> {
    let step = 0.5 / scale;
    let mut drawings = Vec::with_capacity(shapes.len());
    for (ix, shape) in shapes.iter().enumerate() {
        if ix % 256 == 0 && is_stopped() {
            return None;
        }
        drawings.push(shape.as_ref().and_then(|shape| {
            let bounds = shape.bounds()?;
            let line = |line: &Vec<Point>| simplify(line, step);
            let shape = Geometry {
                srid: shape.srid,
                kind: shape.kind,
                points: shape.points.clone(),
                lines: shape.lines.iter().map(line).collect(),
                polygons: shape
                    .polygons
                    .iter()
                    .map(|rings| {
                        let mut rings: Vec<_> = rings.iter().map(line).collect();
                        // What is left of a small hole can't be seen.
                        let mut ix = 0;
                        rings.retain(|ring| {
                            ix += 1;
                            ix == 1 || ring.len() > 3
                        });
                        rings
                    })
                    .collect(),
            };
            Some(Drawing { bounds, shape })
        }));
    }
    Some(Sketch { drawings, scale })
}

/// The way of Ramer, Douglas, and Peucker: keeps the points that are farther
/// than `step` from the line without them.
fn simplify(line: &[Point], step: f64) -> Vec<Point> {
    if line.len() <= 4 {
        return line.to_vec();
    }
    let mut keep = vec![false; line.len()];
    let last = line.len() - 1;
    (keep[0], keep[last]) = (true, true);
    // Not by calling itself: lines can have millions of points.
    let mut parts = Vec::new();
    if line[0] == line[last] {
        // A ring starts where it ends, so it is cut at its farthest point.
        let far = |point: &Point| (point.x - line[0].x).hypot(point.y - line[0].y);
        let farthest = (0..last).max_by(|a, b| far(&line[*a]).total_cmp(&far(&line[*b])));
        let farthest = farthest.unwrap_or(0);
        if farthest == 0 {
            return vec![line[0], line[last]];
        }
        keep[farthest] = true;
        parts.extend([(0, farthest), (farthest, last)]);
    } else {
        parts.push((0, last));
    }
    while let Some((from, to)) = parts.pop() {
        let mut worst = (0., 0);
        for ix in from + 1..to {
            let away = super::distance(line[ix], line[from], line[to]);
            if away > worst.0 {
                worst = (away, ix);
            }
        }
        if worst.0 > step {
            keep[worst.1] = true;
            parts.extend([(from, worst.1), (worst.1, to)]);
        }
    }
    let kept = line.iter().zip(keep).filter(|(_, keep)| *keep);
    kept.map(|(point, _)| *point).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_can_be_seen() {
        let circle: Vec<_> = (0..=10_000)
            .map(|ix| {
                let angle = f64::from(ix % 10_000) / 10_000. * std::f64::consts::TAU;
                Point::new(angle.cos(), angle.sin())
            })
            .collect();
        let coarse = simplify(&circle, 0.01);
        let fine = simplify(&circle, 0.0001);
        assert!((12..100).contains(&coarse.len()), "{}", coarse.len());
        assert!(fine.len() > coarse.len() && fine.len() < 1000);
        assert_eq!(coarse.first(), coarse.last());
        let straight: Vec<_> = (0..100).map(|ix| Point::new(f64::from(ix), 0.)).collect();
        assert_eq!(simplify(&straight, 0.1).len(), 2);
        // A long zigzag takes no deep stack.
        let zigzag: Vec<_> = (0..200_000)
            .map(|ix| Point::new(f64::from(ix), f64::from(ix % 2)))
            .collect();
        assert!(!simplify(&zigzag, 10.).is_empty());
    }

    #[test]
    fn small_ones_can_be_reached() {
        let square = |to: f64| {
            let mut shape = Geometry::default();
            let ring = [(0., 0.), (to, 0.), (to, to), (0., to), (0., 0.)];
            shape.add_polygon(vec![ring.map(|(x, y)| Point::new(x, y)).to_vec()]);
            Some(shape)
        };
        let point = Geometry {
            points: vec![Point::new(1., 1.)],
            ..Geometry::default()
        };
        let shapes = [square(4.), None, Some(point), square(10.)];
        let sketch = sketch(&shapes, 100., || false).unwrap();
        assert_eq!(sketch.at(Point::new(1.05, 1.), 0.1), Some(2));
        assert_eq!(sketch.at(Point::new(2., 2.), 0.1), Some(0));
        assert_eq!(sketch.at(Point::new(8., 8.), 0.1), Some(3));
        assert_eq!(sketch.at(Point::new(11., 8.), 0.1), None);
    }

    #[test]
    fn can_be_stopped() {
        let shapes = vec![None; 1000];
        assert!(sketch(&shapes, 1., || true).is_none());
        assert_eq!(sketch(&shapes, 1., || false).unwrap().drawings.len(), 1000);
    }
}
