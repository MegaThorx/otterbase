use super::{Bounds, Point};

/// The part of a ring inside of `to`. Far outside, a ring can be larger than
/// what can be drawn.
pub fn clip_ring(ring: &[Point], to: &Bounds) -> Vec<Point> {
    let mut points = ring.to_vec();
    let sides: [(bool, f64, bool); 4] = [
        (true, to.min.x, true),
        (true, to.max.x, false),
        (false, to.min.y, true),
        (false, to.max.y, false),
    ];
    for (is_x, edge, keeps_more) in sides {
        let at = |point: &Point| if is_x { point.x } else { point.y };
        let is_in = |point: &Point| (at(point) >= edge) == keeps_more || at(point) == edge;
        let Some(mut last) = points.last().copied() else {
            break;
        };
        let mut kept = Vec::with_capacity(points.len());
        for point in &points {
            if is_in(point) != is_in(&last) {
                let share = (edge - at(&last)) / (at(point) - at(&last));
                kept.push(Point::new(
                    last.x + share * (point.x - last.x),
                    last.y + share * (point.y - last.y),
                ));
            }
            if is_in(point) {
                kept.push(*point);
            }
            last = *point;
        }
        points = kept;
    }
    points
}

/// The parts of a line inside of `to`.
pub fn clip_line(line: &[Point], to: &Bounds) -> Vec<Vec<Point>> {
    let mut parts: Vec<Vec<Point>> = Vec::new();
    for piece in line.windows(2) {
        let Some((from, until)) = clip_piece(piece[0], piece[1], to) else {
            continue;
        };
        match parts.last_mut() {
            Some(part) if part.last() == Some(&from) => part.push(until),
            _ => parts.push(vec![from, until]),
        }
    }
    parts
}

/// The way of Liang and Barsky.
fn clip_piece(a: Point, b: Point, to: &Bounds) -> Option<(Point, Point)> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (mut start, mut end) = (0f64, 1f64);
    for (step, room) in [
        (-dx, a.x - to.min.x),
        (dx, to.max.x - a.x),
        (-dy, a.y - to.min.y),
        (dy, to.max.y - a.y),
    ] {
        if step == 0. {
            if room < 0. {
                return None;
            }
        } else if step < 0. {
            start = start.max(room / step);
        } else {
            end = end.min(room / step);
        }
    }
    let at = |share: f64| match share {
        0. => a,
        1. => b,
        _ => Point::new(a.x + share * dx, a.y + share * dy),
    };
    (start <= end).then(|| (at(start), at(end)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: Bounds = Bounds {
        min: Point::new(0., 0.),
        max: Point::new(10., 10.),
    };

    fn points(points: &[(f64, f64)]) -> Vec<Point> {
        points.iter().map(|(x, y)| Point::new(*x, *y)).collect()
    }

    #[test]
    fn rings_end_at_the_edge() {
        let huge = points(&[
            (-1e9, -1e9),
            (1e9, -1e9),
            (1e9, 1e9),
            (-1e9, 1e9),
            (-1e9, -1e9),
        ]);
        let clipped = clip_ring(&huge, &VIEW);
        assert_eq!(Bounds::of(&clipped), Some(VIEW));
        let inside = points(&[(1., 1.), (2., 1.), (2., 2.), (1., 1.)]);
        assert_eq!(clip_ring(&inside, &VIEW), inside);
        let outside = points(&[(11., 1.), (12., 1.), (12., 2.), (11., 1.)]);
        assert!(clip_ring(&outside, &VIEW).is_empty());
        assert!(clip_ring(&[], &VIEW).is_empty());
    }

    #[test]
    fn lines_come_apart() {
        let line = points(&[(-5., 5.), (5., 5.), (5., 20.), (8., 20.), (8., 5.)]);
        let parts = clip_line(&line, &VIEW);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], points(&[(0., 5.), (5., 5.), (5., 10.)]));
        assert_eq!(parts[1], points(&[(8., 10.), (8., 5.)]));
    }
}
