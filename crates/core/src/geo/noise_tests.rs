//! Shapes that are broken, cut off, or lie about their size.

use super::{Geometry, wkb};
use crate::noise::{Dice, damage, each_seed};

const HAS_Z: u32 = 0x8000_0000;
const HAS_M: u32 = 0x4000_0000;
const HAS_SRID: u32 = 0x2000_0000;

/// Writes shapes as servers do, in one order of bytes or the other.
struct Writer<'a> {
    dice: &'a mut Dice,
    out: Vec<u8>,
    is_little: bool,
    /// Numbers that no map has room for.
    is_wild: bool,
}

impl Writer<'_> {
    fn word(&mut self, word: u32) {
        self.out.extend(match self.is_little {
            true => word.to_le_bytes(),
            false => word.to_be_bytes(),
        });
    }

    fn double(&mut self) {
        const WILD: [f64; 8] = [
            f64::NAN,
            f64::INFINITY,
            f64::MAX,
            f64::MIN,
            1e300,
            -1e155,
            f64::MIN_POSITIVE,
            0.,
        ];
        let number = match self.is_wild && self.dice.one_in(3) {
            true => *self.dice.pick(&WILD),
            false => self.dice.below(360) as f64 / 2. - 90.,
        };
        self.out.extend(match self.is_little {
            true => number.to_le_bytes(),
            false => number.to_be_bytes(),
        });
    }

    /// The start of a shape, and how many numbers each of its points has.
    fn header(&mut self, kind: u32) -> usize {
        self.is_little = !self.dice.one_in(4);
        self.out.push(u8::from(self.is_little));
        let (has_z, has_m) = (self.dice.one_in(4), self.dice.one_in(4));
        let width = 2 + usize::from(has_z) + usize::from(has_m);
        if self.dice.one_in(2) {
            let iso = u32::from(has_z) + 2 * u32::from(has_m);
            self.word(kind + 1000 * iso);
            return width;
        }
        let has_srid = self.dice.one_in(3);
        let flags = [(has_z, HAS_Z), (has_m, HAS_M), (has_srid, HAS_SRID)];
        let flags = flags.iter().filter(|(is_set, _)| *is_set);
        self.word(kind | flags.fold(0, |all, (_, flag)| all | flag));
        if has_srid {
            self.word(4326);
        }
        width
    }

    fn points(&mut self, width: usize) {
        let count = self.dice.below(5);
        self.word(count as u32);
        for _ in 0..count * width {
            self.double();
        }
    }

    fn shape(&mut self, kind: u32, depth: usize) {
        let width = self.header(kind);
        let is_little = self.is_little;
        let parts: &[u32] = match kind {
            1 => {
                (0..width).for_each(|_| self.double());
                return;
            }
            2 | 8 => return self.points(width),
            3 | 17 => {
                let rings = self.dice.below(3);
                self.word(rings as u32);
                (0..rings).for_each(|_| self.points(width));
                return;
            }
            4 => &[1],
            5 => &[2],
            6 => &[3],
            9 => &[2, 8],
            10 => &[2, 8, 9],
            11 => &[2, 8, 9],
            12 => &[3, 10],
            15 => &[3],
            16 => &[17],
            _ => &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 15, 16, 17],
        };
        let count = match depth {
            0 => 0,
            _ => self.dice.below(4),
        };
        self.word(count as u32);
        for _ in 0..count {
            let part = *self.dice.pick(parts);
            self.shape(part, depth - 1);
            self.is_little = is_little;
        }
    }
}

const KINDS: [u32; 15] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 15, 16, 17];

fn shape(dice: &mut Dice, is_wild: bool) -> Vec<u8> {
    let kind = *dice.pick(&KINDS);
    let mut writer = Writer {
        dice,
        out: Vec::new(),
        is_little: true,
        is_wild,
    };
    writer.shape(kind, 3);
    writer.out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Reads it both ways, and looks at what came out.
fn read(bytes: &[u8]) -> Option<Geometry> {
    let read = wkb::read(bytes);
    assert_eq!(read, wkb::read(bytes));
    let from_text = wkb::read_hex(&hex(bytes));
    if let Ok(shape) = &read {
        assert_eq!(from_text.as_ref(), Ok(shape));
    }
    let shape = from_text.ok()?;
    let lines = shape.lines.iter().chain(shape.polygons.iter().flatten());
    let mut points = shape.points.iter().chain(lines.flatten());
    assert!(points.all(|point| point.is_finite()), "{shape:?}");
    // Never much more than was sent: an arc becomes 64 points.
    assert!(shape.size() <= bytes.len() * 4 + 64);
    Some(shape)
}

#[test]
fn whole_shapes_are_read() {
    each_seed(
        1500,
        |dice| shape(dice, false),
        |bytes| {
            read(bytes).expect("it is valid");
            // With the SRID before it, as MySQL has it.
            let with_srid = [&[0xe6, 0x10, 0, 0][..], bytes].concat();
            let shape = wkb::read_hex(&format!("0x{}", hex(&with_srid)));
            assert!(shape.is_ok());
        },
    );
}

#[test]
fn broken_shapes_are_read_or_refused() {
    let make = |dice: &mut Dice| {
        if dice.one_in(8) {
            return dice.bytes(80);
        }
        let is_wild = dice.one_in(2);
        let mut bytes = shape(dice, is_wild);
        if !dice.one_in(4) {
            damage(dice, &mut bytes);
        }
        bytes
    };
    each_seed(3000, make, |bytes| {
        read(bytes);
        for end in 0..bytes.len().min(200) {
            read(&bytes[..end]);
        }
    });
}

#[test]
fn text_that_is_no_shape_is_refused() {
    let make = |dice: &mut Dice| {
        const PIECES: [&str; 8] = [
            "0x",
            "\\x",
            "01",
            "é",
            " ",
            "0101000020E6100000",
            "zz",
            "\n",
        ];
        crate::noise::jumble(dice, &PIECES, 12)
    };
    each_seed(2000, make, |text| {
        assert_eq!(Geometry::read(text), Geometry::read(text));
    });
}

/// Arcs between points that are too far apart to count with.
#[test]
fn arcs_through_the_ends_of_the_numbers_have_a_place() {
    let arc = |points: [f64; 6]| {
        let mut bytes = vec![1, 8, 0, 0, 0, 3, 0, 0, 0];
        bytes.extend(points.iter().flat_map(|number| number.to_le_bytes()));
        read(&bytes)
    };
    let (most, least) = (f64::MAX, f64::MIN);
    // A whole circle, whose middle is known but not how wide it is.
    arc([most, most, least, least, most, most]);
    arc([most, 0., least, 0., most, 0.]);
    arc([most, most, 0., 0., least, least]);
    arc([1e200, 0., 0., 1e200, -1e200, 0.]);
    arc([0., 0., 1e-320, 1e308, 0., 1.]);
}
