//! The outlines of the world's countries, so that a map says something without
//! the internet. `scripts/world-outline` makes the file.

use super::{Geometry, Kind, Place, Point};

pub const BORDERS_SOURCE: &str = "Natural Earth";

static WORLD: &[u8] = include_bytes!("world.bin");

struct Numbers<'a>(std::slice::Iter<'a, u8>);

impl Numbers<'_> {
    fn number(&mut self) -> Option<u32> {
        let mut value = 0;
        for shift in (0..32).step_by(7) {
            let byte = *self.0.next()?;
            value |= u32::from(byte & 127) << shift;
            if byte & 128 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn folded(&mut self) -> Option<i32> {
        let value = self.number()?;
        Some((value >> 1) as i32 ^ -((value & 1) as i32))
    }
}

/// Each country at its place on the map. This takes some milliseconds.
pub fn borders() -> Vec<Option<Geometry>> {
    read(WORLD).unwrap_or_default()
}

fn read(bytes: &[u8]) -> Option<Vec<Option<Geometry>>> {
    let mut numbers = Numbers(bytes.iter());
    let countries = numbers.number()?;
    let mut found = Vec::new();
    for _ in 0..countries {
        let mut country = Geometry {
            kind: Kind::Polygon,
            ..Geometry::default()
        };
        for _ in 0..numbers.number()? {
            let (mut x, mut y) = (0, 0);
            let mut ring = Vec::new();
            for _ in 0..numbers.number()? {
                x += numbers.folded()?;
                y += numbers.folded()?;
                let degrees = Point::new(f64::from(x) / 100., f64::from(y) / 100.);
                ring.push(Place::Degrees.of(degrees));
            }
            // Holes go the other way in the file already.
            country.polygons.push(vec![ring]);
        }
        found.push(Some(country));
    }
    numbers.0.next().is_none().then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_the_countries_of_the_world() {
        let world = read(WORLD).unwrap();
        assert!(world.len() > 200, "{}", world.len());
        let at = |x, y| {
            let place = Place::Degrees.of(Point::new(x, y));
            let has = |country: &&Option<Geometry>| {
                country
                    .as_ref()
                    .is_some_and(|country| country.is_hit(place, 0.))
            };
            world.iter().filter(has).count()
        };
        // Vienna, Kansas, and the middle of the Atlantic.
        assert_eq!(
            (at(16.37, 48.21), at(-98.4, 38.5), at(-40., 30.)),
            (1, 1, 0)
        );
        let size: usize = world.iter().flatten().map(Geometry::size).sum();
        assert!(size > 50_000, "{size}");
    }
}
