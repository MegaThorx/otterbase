//! Areas as large as what they stand for, next to each other without gaps.

/// Where a pebble lies, in the unit of the area given.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Smaller shares than this are put together.
const LEAST: f64 = 0.02;
const MOST: usize = 11;

/// How many of these get a pebble of their own. The others share one. The
/// largest have to come first.
pub fn shown(sizes: &[u64]) -> usize {
    let total: f64 = sizes.iter().map(|size| *size as f64).sum();
    let large = sizes.iter().take(MOST);
    let large = large.take_while(|size| **size > 0 && **size as f64 >= total * LEAST);
    let large = large.count();
    let some = sizes.iter().filter(|size| **size > 0).count();
    // One alone needs no pebble for others.
    if some == large + 1 { some } else { large }
}

/// Lays them out from the left, as square as they can be. The largest have to
/// come first.
pub fn lay_out(sizes: &[u64], width: f32, height: f32) -> Vec<Place> {
    let total: f64 = sizes.iter().map(|size| *size as f64).sum();
    if total <= 0. || width <= 0. || height <= 0. {
        return Vec::new();
    }
    let scale = f64::from(width) * f64::from(height) / total;
    let areas: Vec<f32> = sizes.iter().map(|it| (*it as f64 * scale) as f32).collect();
    let mut free = Place {
        x: 0.,
        y: 0.,
        width,
        height,
    };
    let mut places = Vec::with_capacity(areas.len());
    let mut from = 0;
    while from < areas.len() {
        let is_wide = free.width >= free.height;
        let side = if is_wide { free.height } else { free.width };
        let mut to = from + 1;
        while to < areas.len() && worst(&areas[from..=to], side) <= worst(&areas[from..to], side) {
            to += 1;
        }
        let row: f32 = areas[from..to].iter().sum();
        let depth = if side > 0. { row / side } else { 0. };
        let mut at = 0.;
        for area in &areas[from..to] {
            let length = if depth > 0. { area / depth } else { 0. };
            places.push(match is_wide {
                true => Place {
                    x: free.x,
                    y: free.y + at,
                    width: depth,
                    height: length,
                },
                false => Place {
                    x: free.x + at,
                    y: free.y,
                    width: length,
                    height: depth,
                },
            });
            at += length;
        }
        match is_wide {
            true => {
                free.x += depth;
                free.width = (free.width - depth).max(0.);
            }
            false => {
                free.y += depth;
                free.height = (free.height - depth).max(0.);
            }
        }
        from = to;
    }
    places
}

/// How far from a square the worst of a row is.
fn worst(areas: &[f32], side: f32) -> f32 {
    let sum: f32 = areas.iter().sum();
    let depth = sum / side.max(f32::EPSILON);
    let each = areas.iter().map(|area| {
        let length = area / depth.max(f32::EPSILON);
        (depth / length.max(f32::EPSILON)).max(length / depth.max(f32::EPSILON))
    });
    each.fold(0., f32::max)
}

#[cfg(test)]
mod tests {
    use super::{lay_out, shown};

    #[test]
    fn pebbles_fill_the_area_without_overlapping() {
        let sizes = [780, 310, 188, 44, 31, 30, 17, 1];
        let places = lay_out(&sizes, 1100., 330.);
        assert_eq!(places.len(), sizes.len());
        let total: u64 = sizes.iter().sum();
        for (size, one) in sizes.iter().zip(&places) {
            let share = one.width * one.height / (1100. * 330.);
            assert!((share - *size as f32 / total as f32).abs() < 0.001);
            assert!(one.x + one.width < 1100.1 && one.y + one.height < 330.1);
        }
        for (ix, a) in places.iter().enumerate() {
            for b in &places[ix + 1..] {
                let x = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
                let y = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
                assert!(x < 0.1 || y < 0.1, "{a:?} {b:?}");
            }
        }
        assert!(lay_out(&[], 100., 100.).is_empty());
        assert!(lay_out(&[0, 0], 100., 100.).is_empty());
    }

    #[test]
    fn small_ones_are_put_together() {
        assert_eq!(shown(&[1000, 500, 3, 2, 1]), 2);
        // One alone keeps its name.
        assert_eq!(shown(&[1000, 500, 3, 0, 0]), 3);
        assert_eq!(shown(&[10; 30]), 11);
        assert_eq!(shown(&[0, 0]), 0);
    }
}
