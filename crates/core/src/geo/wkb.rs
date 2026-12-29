//! Reads shapes as PostGIS and MySQL send them: well-known binary, in its
//! extended and its ISO form, usually written in hex.

use super::{Geometry, Kind, Point};

/// Deeper than anything sensible, and far from the end of the stack.
const MAX_DEPTH: usize = 32;
/// Into how many straight pieces an arc is cut at most.
const ARC_PIECES: f64 = 64.;

const HAS_Z: u32 = 0x8000_0000;
const HAS_M: u32 = 0x4000_0000;
const HAS_SRID: u32 = 0x2000_0000;

/// Reads hex, with or without the `\x` of a `bytea` or the `0x` of MySQL.
pub(super) fn read_hex(text: &str) -> Result<Geometry, String> {
    let text = text.trim();
    let hex = text.strip_prefix("\\x").or_else(|| text.strip_prefix("0x"));
    let hex = hex.unwrap_or(text).as_bytes();
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return Err("This isn't a shape.".into());
    }
    let digit = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    let bytes: Option<Vec<u8>> = hex
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect();
    let bytes = bytes.ok_or("This isn't a shape.")?;
    read(&bytes).or_else(|error| {
        // MySQL has the SRID before it, and longitude first whatever the SRID
        // says. No shape can be read both ways, as the lengths differ.
        let (srid, rest) = bytes.split_first_chunk::<4>().ok_or(error.clone())?;
        let mut geometry = read(rest).map_err(|_| error)?;
        geometry.srid = Some(u32::from_le_bytes(*srid)).filter(|srid| *srid != 0);
        Ok(geometry)
    })
}

pub(super) fn read(bytes: &[u8]) -> Result<Geometry, String> {
    let mut reader = Reader {
        rest: bytes,
        is_little: true,
    };
    let mut geometry = Geometry::default();
    reader.shape(&mut geometry, 0)?;
    match reader.rest.is_empty() {
        true => Ok(geometry),
        false => Err("There is something behind the shape.".into()),
    }
}

struct Reader<'a> {
    rest: &'a [u8],
    is_little: bool,
}

/// What a header says about what follows.
struct Header {
    kind: u32,
    /// Numbers for each point.
    width: usize,
    srid: Option<u32>,
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let (found, rest) = self
            .rest
            .split_first_chunk::<N>()
            .ok_or("The shape is cut off.")?;
        self.rest = rest;
        Ok(*found)
    }

    fn number(&mut self) -> Result<u32, String> {
        let bytes = self.take::<4>()?;
        Ok(match self.is_little {
            true => u32::from_le_bytes(bytes),
            false => u32::from_be_bytes(bytes),
        })
    }

    fn double(&mut self) -> Result<f64, String> {
        let bytes = self.take::<8>()?;
        Ok(match self.is_little {
            true => f64::from_le_bytes(bytes),
            false => f64::from_be_bytes(bytes),
        })
    }

    /// A count of things that take at least `size` bytes each. One that can't
    /// be true is refused before any memory is taken for it.
    fn count(&mut self, size: usize) -> Result<usize, String> {
        let count = self.number()? as usize;
        match count.checked_mul(size) {
            Some(bytes) if bytes <= self.rest.len() => Ok(count),
            _ => Err("The shape is cut off.".into()),
        }
    }

    fn header(&mut self) -> Result<Header, String> {
        self.is_little = match self.take::<1>()? {
            [0] => false,
            [1] => true,
            _ => return Err("This isn't a shape.".into()),
        };
        let word = self.number()?;
        let srid = match word & HAS_SRID {
            0 => None,
            _ => Some(self.number()?),
        };
        let plain = word & !(HAS_Z | HAS_M | HAS_SRID);
        let iso = plain / 1000;
        if iso > 3 {
            return Err("This isn't a shape.".into());
        }
        let has_z = word & HAS_Z != 0 || iso == 1 || iso == 3;
        let has_m = word & HAS_M != 0 || iso == 2 || iso == 3;
        Ok(Header {
            kind: plain % 1000,
            width: 2 + usize::from(has_z) + usize::from(has_m),
            srid,
        })
    }

    fn point(&mut self, width: usize) -> Result<Point, String> {
        let point = Point::new(self.double()?, self.double()?);
        for _ in 2..width {
            self.double()?;
        }
        Ok(point)
    }

    /// Without those that have no place.
    fn points(&mut self, width: usize) -> Result<Vec<Point>, String> {
        let count = self.count(width * 8)?;
        let mut points = Vec::with_capacity(count);
        for _ in 0..count {
            let point = self.point(width)?;
            if point.is_finite() {
                points.push(point);
            }
        }
        Ok(points)
    }

    fn rings(&mut self, width: usize) -> Result<Vec<Vec<Point>>, String> {
        let count = self.count(4)?;
        (0..count).map(|_| self.points(width)).collect()
    }

    fn shape(&mut self, into: &mut Geometry, depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err("The shape is nested too deeply.".into());
        }
        let header = self.header()?;
        if depth == 0 {
            into.srid = header.srid.filter(|srid| *srid != 0);
            into.kind = Kind::of(header.kind);
        }
        let width = header.width;
        match header.kind {
            1 => {
                let point = self.point(width)?;
                // This is how an empty one is written.
                if point.is_finite() {
                    into.points.push(point);
                }
            }
            2 => into.add_line(self.points(width)?),
            3 | 17 => {
                let rings = self.rings(width)?;
                into.add_polygon(rings);
            }
            4..=7 | 11 | 12 | 15 | 16 => {
                // The smallest has a header and a count.
                let count = self.count(9)?;
                let is_little = self.is_little;
                for _ in 0..count {
                    self.shape(into, depth + 1)?;
                    self.is_little = is_little;
                }
            }
            8 => into.add_line(bend(&self.points(width)?)),
            9 => {
                let line = self.pieces(depth)?;
                into.add_line(line);
            }
            10 => {
                let count = self.count(9)?;
                let rings: Result<_, _> = (0..count).map(|_| self.curve(depth + 1)).collect();
                into.add_polygon(rings?);
            }
            kind => return Err(format!("Shapes of the type {kind} can't be drawn.")),
        }
        Ok(())
    }

    /// Lines and arcs that go on where the one before ends.
    fn pieces(&mut self, depth: usize) -> Result<Vec<Point>, String> {
        let count = self.count(9)?;
        let is_little = self.is_little;
        let mut line: Vec<Point> = Vec::new();
        for _ in 0..count {
            let piece = self.curve(depth + 1)?;
            self.is_little = is_little;
            let is_joined = line.last().is_some() && line.last() == piece.first();
            line.extend(piece.into_iter().skip(usize::from(is_joined)));
        }
        Ok(line)
    }

    /// A line of its own kind inside of another shape.
    fn curve(&mut self, depth: usize) -> Result<Vec<Point>, String> {
        if depth > MAX_DEPTH {
            return Err("The shape is nested too deeply.".into());
        }
        let is_little = self.is_little;
        let header = self.header()?;
        let line = match header.kind {
            2 => self.points(header.width)?,
            8 => bend(&self.points(header.width)?),
            9 => self.pieces(depth)?,
            kind => return Err(format!("Shapes of the type {kind} can't be drawn.")),
        };
        self.is_little = is_little;
        Ok(line)
    }
}

/// Straight pieces along arcs, each through three points.
fn bend(points: &[Point]) -> Vec<Point> {
    let Some(first) = points.first() else {
        return Vec::new();
    };
    let mut line = vec![*first];
    for arc in points.windows(3).step_by(2) {
        let [a, b, c] = arc else { continue };
        line.extend(arc_pieces(*a, *b, *c));
    }
    line
}

/// Without the start.
fn arc_pieces(a: Point, b: Point, c: Point) -> Vec<Point> {
    use std::f64::consts::TAU;
    // A whole circle is written with the same start and end, and the point on
    // the other side between them.
    let (center, is_whole) = if a == c {
        (Point::new((a.x + b.x) / 2., (a.y + b.y) / 2.), true)
    } else {
        let d = 2. * (a.x * (b.y - c.y) + b.x * (c.y - a.y) + c.x * (a.y - b.y));
        let square = |p: Point| p.x * p.x + p.y * p.y;
        let x = square(a) * (b.y - c.y) + square(b) * (c.y - a.y) + square(c) * (a.y - b.y);
        let y = square(a) * (c.x - b.x) + square(b) * (a.x - c.x) + square(c) * (b.x - a.x);
        let center = Point::new(x / d, y / d);
        if !center.is_finite() {
            // The three are on one line.
            return vec![b, c];
        }
        (center, false)
    };
    let radius = (a.x - center.x).hypot(a.y - center.y);
    let angle = |p: Point| (p.y - center.y).atan2(p.x - center.x);
    let start = angle(a);
    let turn = |p: Point| (angle(p) - start).rem_euclid(TAU);
    let sweep = match (is_whole, turn(b) <= turn(c)) {
        (true, _) => TAU,
        (_, true) => turn(c),
        (_, false) => turn(c) - TAU,
    };
    let pieces = (sweep.abs() / TAU * ARC_PIECES).ceil().max(1.);
    let mut line: Vec<_> = (1..pieces as usize)
        .map(|piece| {
            let angle = start + sweep * piece as f64 / pieces;
            Point::new(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
            )
        })
        .collect();
    if !line.iter().all(|point| point.is_finite()) {
        // The points are too far apart to count with.
        return vec![b, c];
    }
    line.push(c);
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    // As PostGIS 3.5 wrote them.
    const POINT: &str = "0101000020E6100000295C8FC2F5583040CDCCCCCCCC1C4840";
    const EMPTY: &str = "0101000020E6100000000000000000F87F000000000000F87F";

    fn bytes(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    fn word(value: u32) -> [u8; 4] {
        value.to_le_bytes()
    }

    fn doubles(values: &[f64]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    #[test]
    fn reads_what_postgis_sends() {
        let point = read_hex(POINT).unwrap();
        assert_eq!((point.srid, point.kind), (Some(4326), Kind::Point));
        assert_eq!(point.points, [Point::new(16.3475, 48.225)]);
        assert!(read_hex(EMPTY).unwrap().is_empty());
        assert_eq!(read_hex(&format!("\\x{POINT}")).unwrap(), point);
        assert_eq!(read_hex(&POINT.to_lowercase()).unwrap(), point);
    }

    #[test]
    fn reads_what_mysql_keeps() {
        let hex = "E61000000101000000295C8FC2F5583040CDCCCCCCCC1C4840";
        assert_eq!(read_hex(hex).unwrap(), read_hex(POINT).unwrap());
        let plain = read_hex("0x000000000101000000000000000000F03F0000000000000040").unwrap();
        assert_eq!((plain.srid, plain.points), (None, vec![Point::new(1., 2.)]));
    }

    #[test]
    fn drops_height_and_measure() {
        let line = |kind: u32, width: usize| {
            let mut all = Vec::new();
            for at in [0., 1.] {
                all.extend([at, at + 10.]);
                all.extend(vec![99.; width - 2]);
            }
            read(&bytes(&[&[1], &word(kind), &word(2), &doubles(&all)])).unwrap()
        };
        let flat = line(2, 2);
        assert_eq!(flat.lines[0].len(), 2);
        assert_eq!(line(2 | HAS_Z, 3), flat);
        assert_eq!(line(2 | HAS_Z | HAS_M, 4), flat);
        assert_eq!(line(1002, 3), flat);
        assert_eq!(line(3002, 4), flat);
    }

    #[test]
    fn parts_can_have_another_order_of_bytes() {
        let big = |value: f64| value.to_be_bytes();
        let inner = [&[0][..], &1u32.to_be_bytes(), &big(3.), &big(4.)].concat();
        let little = bytes(&[&[1], &word(1), &doubles(&[5., 6.])]);
        let both = bytes(&[&[1], &word(4), &word(2), &inner, &little]);
        let points = read(&both).unwrap().points;
        assert_eq!(points, [Point::new(3., 4.), Point::new(5., 6.)]);
    }

    #[test]
    fn nonsense_is_an_error_and_takes_no_memory() {
        for text in ["", "0", "zz", "01", "hello", "0101000020E6100000", "05"] {
            assert!(read_hex(text).is_err(), "{text}");
        }
        // Four thousand million points.
        let huge = bytes(&[&[1], &word(2), &word(u32::MAX)]);
        assert!(read(&huge).is_err());
        let huge = bytes(&[&[1], &word(3), &word(u32::MAX / 4), &word(9)]);
        assert!(read(&huge).is_err());
        let mut deep = Vec::new();
        for _ in 0..100_000 {
            deep.extend(bytes(&[&[1], &word(7), &word(1)]));
        }
        assert!(read(&deep).unwrap_err().contains("deeply"));
        let mut more = bytes(&[&[1], &word(1), &doubles(&[1., 2.])]);
        more.push(0);
        assert!(read(&more).is_err());
    }

    #[test]
    fn arcs_are_round() {
        // The upper half of a circle around the origin, from the left.
        let half = [Point::new(-1., 0.), Point::new(0., 1.), Point::new(1., 0.)];
        let line = bend(&half);
        assert!(line.len() > 16);
        assert!(line.iter().all(|p| (p.x.hypot(p.y) - 1.).abs() < 1e-9));
        assert!(line.iter().all(|p| p.y > -1e-9));
        let whole = bend(&[half[0], half[2], half[0]]);
        assert!(whole.iter().any(|p| p.y < -0.9) && whole.iter().any(|p| p.y > 0.9));
        let flat = [Point::new(0., 0.), Point::new(1., 1.), Point::new(2., 2.)];
        assert_eq!(bend(&flat), flat);
    }
}
