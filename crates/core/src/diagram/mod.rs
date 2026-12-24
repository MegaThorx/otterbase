//! Diagrams of tables and how they refer to each other. Knows nothing about a
//! screen: the interface paints a [`Drawing`], and [`svg`] writes the same one
//! to a file.
//!
//! [`Graph::read`] takes what [`Contents`] asks for out of a catalog,
//! [`Drawing::new`] makes boxes of it and finds places for those that have
//! none, and leads the lines around them. All of that can be done on any
//! thread, and gives the same result each time.

mod graph;
mod layout;
mod look;
mod place;
mod raster;
mod route;
mod svg;

use std::{collections::BTreeMap, ops::Range};

use serde::{Deserialize, Serialize};

pub use graph::{Contents, Graph, Link, Table, TableColumn, short_type};
pub use look::{COLORS, Look};
pub use place::{Camera, Point, Rect, Size};
pub use raster::{Picture, png};
pub use route::STUB;
pub use svg::{Colors, svg};

use crate::catalog::ObjectName;
use route::End;

/// The height of the part with the name of a table, and of each column.
pub const HEAD: f32 = 30.;
pub const ROW: f32 = 19.;
/// Below the last column.
pub const FOOT: f32 = 5.;
/// The room for what marks a key, at the left of a column.
pub const MARK: f32 = 26.;
pub const PADDING: f32 = 10.;
/// The size of a table's name, of what is in it, and of the marks.
pub const NAME_SIZE: f32 = 13.;
pub const TEXT_SIZE: f32 = 12.;
pub const MARK_SIZE: f32 = 8.5;
const LEAST_WIDTH: f32 = 110.;
const MOST_NAME: f32 = 260.;
const MOST_TYPE: f32 = 150.;
/// Between the name of a column and its type.
const APART: f32 = 16.;

/// How much of each table is shown.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Detail {
    Names,
    Keys,
    #[default]
    Columns,
}

/// How wide letters are, so that texts can be measured on any thread.
#[derive(Debug, Clone, PartialEq)]
pub struct Letters {
    /// Those from space to `~`, at a size of 1.
    pub widths: Vec<f32>,
    pub bold: Vec<f32>,
    /// All others.
    pub other: f32,
}

impl Default for Letters {
    /// About right for most fonts.
    fn default() -> Self {
        Self {
            widths: vec![0.56; 95],
            bold: vec![0.6; 95],
            other: 0.8,
        }
    }
}

impl Letters {
    fn width(&self, text: &str, size: f32, bold: bool) -> f32 {
        let widths = if bold { &self.bold } else { &self.widths };
        let letters = text.chars().map(|letter| {
            let ix = (letter as usize).checked_sub(32);
            ix.and_then(|ix| widths.get(ix))
                .copied()
                .unwrap_or(match letter as u32 {
                    // Wide ones, as in Chinese.
                    0x1100..=0x11ff
                    | 0x2e80..=0xa4cf
                    | 0xac00..=0xd7a3
                    | 0xf900..=0xfaff
                    | 0xff00.. => 1.1,
                    _ => self.other,
                })
        });
        letters.sum::<f32>() * size
    }

    /// The text, cut off if it is too wide, and its width.
    fn fit(&self, text: &str, size: f32, bold: bool, most: f32) -> Text {
        let width = self.width(text, size, bold);
        if width <= most {
            return Text {
                text: text.to_owned(),
                width,
            };
        }
        let mut short: String = text.to_owned();
        while !short.is_empty() && self.width(&short, size, bold) + self.other * size > most {
            short.pop();
        }
        short.push('…');
        let width = self.width(&short, size, bold);
        Text { text: short, width }
    }
}

/// A text as it is shown, and how wide it is at full size.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Text {
    pub text: String,
    pub width: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Card {
    pub rect: Rect,
    pub name: Text,
    pub rows: Vec<CardRow>,
}

/// A column that is shown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardRow {
    /// Where it is in the columns of the table.
    pub column: usize,
    pub name: Text,
    pub type_name: Text,
}

/// Where each table is.
pub type Spots = BTreeMap<ObjectName, Point>;

/// Everything that is to be painted, in its place.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Drawing {
    pub graph: Graph,
    pub detail: Detail,
    /// One for each table.
    pub cards: Vec<Card>,
    /// The corners of the line of each link, from the table with the key to
    /// the one it refers to.
    pub ways: Vec<Vec<Point>>,
}

impl Drawing {
    /// Tables without a spot get one, and the others stay where they are.
    pub fn new(graph: Graph, detail: Detail, letters: &Letters, spots: &Spots) -> Self {
        let schema = graph.tables.iter().filter(|table| !table.is_outside);
        let mut schemas = schema.map(|table| &table.name.schema);
        let first = schemas.next().cloned();
        let is_single = schemas.all(|schema| Some(schema) == first.as_ref());
        let mut cards: Vec<Card> = graph
            .tables
            .iter()
            .map(|table| {
                let is_near = is_single && Some(&table.name.schema) == first.as_ref();
                card(table, detail, letters, !is_near)
            })
            .collect();
        let sizes: Vec<Size> = cards
            .iter()
            .map(|card| Size {
                width: card.rect.width,
                height: card.rect.height,
            })
            .collect();
        let links: Vec<_> = graph
            .links
            .iter()
            .map(|link| (link.from, link.to))
            .collect();
        let known = graph
            .tables
            .iter()
            .map(|table| spots.get(&table.name).copied());
        let known: Vec<_> = known.collect();
        let places = layout::arrange_new(&sizes, &links, &known);
        for (card, place) in cards.iter_mut().zip(places) {
            (card.rect.x, card.rect.y) = (place.x, place.y);
        }
        let mut drawing = Self {
            graph,
            detail,
            cards,
            ways: Vec::new(),
        };
        drawing.ways = drawing.routes(0..drawing.graph.links.len());
        drawing
    }

    fn routes(&self, links: Range<usize>) -> Vec<Vec<Point>> {
        let boxes: Vec<Rect> = self.cards.iter().map(|card| card.rect).collect();
        let lines = self.graph.links[links].iter().map(|link| self.ends(link));
        route::route(&boxes, &lines.collect::<Vec<_>>(), false)
    }

    /// Finds the way again for these lines only, fast enough to follow the
    /// pointer.
    pub fn reroute(&mut self, links: &[usize]) {
        let boxes: Vec<Rect> = self.cards.iter().map(|card| card.rect).collect();
        let lines: Vec<_> = links
            .iter()
            .map(|ix| self.ends(&self.graph.links[*ix]))
            .collect();
        for (ix, way) in links.iter().zip(route::route(&boxes, &lines, true)) {
            self.ways[*ix] = way;
        }
    }

    fn ends(&self, link: &Link) -> (End, End) {
        let end = |table: usize, columns: &[String]| End {
            table,
            y: self.height_of(table, columns.first().map(String::as_str)),
        };
        (
            end(link.from, &link.columns),
            end(link.to, &link.referenced_columns),
        )
    }

    /// The middle of a column, or of the head if the column isn't shown.
    pub fn height_of(&self, table: usize, column: Option<&str>) -> f32 {
        let (card, columns) = (&self.cards[table], &self.graph.tables[table].columns);
        let row = column.and_then(|name| {
            let mut rows = card.rows.iter();
            rows.position(|row| columns[row.column].name == name)
        });
        card.rect.y
            + match row {
                Some(row) => HEAD + ROW * (row as f32 + 0.5),
                None => HEAD / 2.,
            }
    }

    pub fn bounds(&self) -> Option<Rect> {
        let ways = self
            .ways
            .iter()
            .flatten()
            .map(|at| Rect::new(at.x, at.y, 0., 0.));
        Rect::around(self.cards.iter().map(|card| card.rect).chain(ways))
    }

    pub fn spots(&self) -> Spots {
        let cards = self.graph.tables.iter().zip(&self.cards);
        cards
            .map(|(table, card)| (table.name.clone(), Point::new(card.rect.x, card.rect.y)))
            .collect()
    }

    /// The table at a place. Later ones are on top.
    pub fn table_at(&self, at: Point) -> Option<usize> {
        self.cards.iter().rposition(|card| card.rect.has(at))
    }

    /// The column of a table at this height.
    pub fn column_at(&self, table: usize, y: f32) -> Option<usize> {
        let card = self.cards.get(table)?;
        let row = (y - card.rect.y - HEAD) / ROW;
        (row >= 0.)
            .then(|| card.rows.get(row as usize))?
            .map(|row| row.column)
    }

    /// The line closest to a place, if it isn't farther away than `within`.
    pub fn link_at(&self, at: Point, within: f32) -> Option<usize> {
        let far = |way: &Vec<Point>| {
            let parts = way.windows(2).map(|pair| {
                let part = Rect::between(pair[0], pair[1]);
                let x = (part.x - at.x).max(at.x - part.right()).max(0.);
                let y = (part.y - at.y).max(at.y - part.bottom()).max(0.);
                x.max(y)
            });
            parts.fold(f32::MAX, f32::min)
        };
        let ways = self.ways.iter().enumerate().map(|(ix, way)| (far(way), ix));
        let best = ways.min_by(|a, b| a.0.total_cmp(&b.0));
        best.filter(|(far, _)| *far <= within).map(|(_, ix)| ix)
    }

    /// The links from or to a table.
    pub fn links_of(&self, table: usize) -> impl Iterator<Item = usize> + '_ {
        let links = self.graph.links.iter().enumerate();
        links
            .filter(move |(_, link)| link.from == table || link.to == table)
            .map(|(ix, _)| ix)
    }
}

fn card(table: &Table, detail: Detail, letters: &Letters, with_schema: bool) -> Card {
    let name = match with_schema {
        true => table.name.to_string(),
        false => table.name.name.clone(),
    };
    let name = letters.fit(&name, NAME_SIZE, true, MOST_NAME + MARK);
    let shown = table
        .columns
        .iter()
        .enumerate()
        .filter(|(_, column)| match detail {
            Detail::Names => false,
            Detail::Keys => column.is_primary || column.is_linked,
            // Of those that stand at the edge, only the relations count.
            Detail::Columns => !table.is_outside || column.is_primary || column.is_linked,
        });
    let rows: Vec<CardRow> = shown
        .map(|(ix, column)| CardRow {
            column: ix,
            name: letters.fit(&column.name, TEXT_SIZE, false, MOST_NAME),
            type_name: letters.fit(&column.type_name, TEXT_SIZE, false, MOST_TYPE),
        })
        .collect();
    let widest = |width: fn(&CardRow) -> f32| rows.iter().map(width).fold(0., f32::max);
    let columns = MARK + widest(|row| row.name.width + row.type_name.width) + APART + PADDING;
    let width = (name.width + PADDING * 2.).max(LEAST_WIDTH);
    let width = if rows.is_empty() {
        width
    } else {
        width.max(columns)
    };
    let foot = if rows.is_empty() { 0. } else { FOOT };
    Card {
        rect: Rect::new(0., 0., width.ceil(), HEAD + ROW * rows.len() as f32 + foot),
        name,
        rows,
    }
}

/// The signs at the two ends of a line, that say how many rows there can be,
/// as strokes and a circle.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sign {
    pub strokes: [Option<(Point, Point)>; 3],
    /// Its middle. It stands for "or none".
    pub circle: Option<Point>,
}

/// The radius of the circle in a [`Sign`].
pub const CIRCLE: f32 = 3.5;

impl Sign {
    /// At the first corner of `way`, or with `is_last` at the last one.
    fn at(way: &[Point], is_last: bool, is_many: bool, is_optional: bool) -> Self {
        let ends = match is_last {
            true => (
                way.last(),
                way.len().checked_sub(2).and_then(|ix| way.get(ix)),
            ),
            false => (way.first(), way.get(1)),
        };
        let (Some(end), Some(next)) = ends else {
            return Self::default();
        };
        let away = if next.x < end.x { -1. } else { 1. };
        let at = |out: f32, y: f32| Point::new(end.x + away * out, end.y + y);
        let bar = |out: f32| Some((at(out, -5.), at(out, 5.)));
        match is_many {
            true => Self {
                strokes: [
                    Some((at(10., 0.), at(0., -6.))),
                    Some((at(10., 0.), at(0., 6.))),
                    None,
                ],
                circle: is_optional.then(|| at(10. + CIRCLE, 0.)),
            },
            false => Self {
                strokes: [bar(6.), if is_optional { None } else { bar(10.) }, None],
                circle: is_optional.then(|| at(10. + CIRCLE, 0.)),
            },
        }
    }

    /// For the table with the key, and for the one it refers to.
    pub fn both(link: &Link, way: &[Point]) -> [Self; 2] {
        [
            // No row has to be referred to.
            Self::at(way, false, link.is_many, true),
            Self::at(way, true, false, link.is_optional),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::{graph::tests::catalog, *};

    fn drawing(detail: Detail, spots: &Spots) -> Drawing {
        let catalog = catalog(&[
            (
                "customers",
                &[
                    "id",
                    "name",
                    "a_column_with_a_name_that_is_far_too_long_to_be_shown_whole",
                ],
            ),
            ("orders", &["id", "customer_id > customers", "note"]),
        ]);
        let graph = Graph::read(&catalog, &Contents::schema("s"));
        Drawing::new(graph, detail, &Letters::default(), spots)
    }

    #[test]
    fn shows_as_much_as_was_asked_for() {
        let rows = |detail| {
            let cards = drawing(detail, &Spots::new()).cards;
            cards.iter().map(|card| card.rows.len()).collect::<Vec<_>>()
        };
        assert_eq!(rows(Detail::Names), [0, 0]);
        assert_eq!(rows(Detail::Keys), [1, 2]);
        assert_eq!(rows(Detail::Columns), [3, 3]);
        let all = drawing(Detail::Columns, &Spots::new());
        let long = &all.cards[0].rows[2].name;
        assert!(long.text.ends_with('…') && long.width <= MOST_NAME);
    }

    #[test]
    fn finds_what_is_at_a_place() {
        let all = drawing(Detail::Columns, &Spots::new());
        let orders = all.cards[1].rect;
        let y = all.height_of(1, Some("customer_id"));
        let at = Point::new(orders.x + 5., y);
        assert_eq!(all.table_at(at), Some(1));
        assert_eq!(all.column_at(1, y), Some(1));
        assert_eq!(all.column_at(1, orders.y + 3.), None);
        let way = &all.ways[0];
        assert_eq!(way[0].y, y);
        let near = Point::new((way[0].x + way[1].x) / 2., way[0].y + 2.);
        assert_eq!(all.link_at(near, 4.), Some(0));
        assert_eq!(all.link_at(near, 1.), None);
        assert_eq!(all.table_at(Point::new(-500., 0.)), None);
    }

    #[test]
    fn moved_tables_stay_and_lines_follow() {
        let mut spots = Spots::new();
        spots.insert(ObjectName::new("s", "orders"), Point::new(-900., 40.));
        let mut all = drawing(Detail::Columns, &spots);
        assert_eq!(
            all.spots()[&ObjectName::new("s", "orders")],
            Point::new(-900., 40.)
        );
        assert!(!all.cards[0].rect.overlaps(&all.cards[1].rect));
        all.cards[1].rect.x = 2000.;
        all.reroute(&[0]);
        assert!(all.ways[0][0].x >= 2000.);
        let [many, one] = Sign::both(&all.graph.links[0], &all.ways[0]);
        assert!(many.circle.is_some() && one.circle.is_none());
    }
}
