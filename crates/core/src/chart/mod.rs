//! Charts, from rows to shapes. Knows nothing about a screen: the interface
//! paints the shapes of a [`Plot`], and [`Plot::svg`] writes the same ones to
//! a file.
//!
//! [`ChartData`] holds the columns of a result, [`ChartSpec`] says what to
//! draw, [`prepare`] groups and thins out the rows, and [`Plot::new`] puts the
//! resulting [`Chart`] into a rectangle.

mod data;
mod plot;
mod prepare;
mod scale;
mod svg;

use serde::{Deserialize, Serialize};

pub use data::{ChartColumn, ChartData, Values};
pub use plot::{Align, Hover, HoverValue, Look, Paint, Plot, Point, Shape};
pub use prepare::prepare;
pub use scale::Unit;
pub use svg::Theme;

/// Colors for series. More of them can't be told apart, so what is left is
/// put together as “Other”.
pub const MAX_SERIES: usize = 8;

/// The color of “Other”.
pub const OTHER: usize = usize::MAX;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChartKind {
    #[default]
    Bar,
    Line,
    Area,
    Scatter,
    Pie,
}

impl ChartKind {
    pub const ALL: [Self; 5] = [Self::Bar, Self::Line, Self::Area, Self::Scatter, Self::Pie];

    pub fn name(self) -> &'static str {
        match self {
            Self::Bar => "Bars",
            Self::Line => "Lines",
            Self::Area => "Areas",
            Self::Scatter => "Points",
            Self::Pie => "Pie",
        }
    }
}

/// What to do with several rows at one place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Aggregate {
    #[default]
    Sum,
    Average,
    Smallest,
    Largest,
    /// Counts rows that have a value.
    Count,
}

impl Aggregate {
    pub const ALL: [Self; 5] = [
        Self::Sum,
        Self::Average,
        Self::Smallest,
        Self::Largest,
        Self::Count,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Sum => "Sum",
            Self::Average => "Average",
            Self::Smallest => "Smallest",
            Self::Largest => "Largest",
            Self::Count => "Count",
        }
    }
}

/// Puts moments together that are in the same stretch of time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Bucket {
    /// Every moment for itself, as long as they all fit.
    #[default]
    Auto,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl Bucket {
    pub const ALL: [Self; 7] = [
        Self::Auto,
        Self::Minute,
        Self::Hour,
        Self::Day,
        Self::Week,
        Self::Month,
        Self::Year,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "As it is",
            Self::Minute => "By minute",
            Self::Hour => "By hour",
            Self::Day => "By day",
            Self::Week => "By week",
            Self::Month => "By month",
            Self::Year => "By year",
        }
    }
}

/// What to draw. Columns are given by their place in the result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChartSpec {
    pub kind: ChartKind,
    /// Without one, rows are numbered.
    pub x: Option<usize>,
    /// Without any, rows are counted.
    pub y: Vec<usize>,
    /// One series for each value of this column.
    pub group: Option<usize>,
    pub aggregate: Aggregate,
    pub bucket: Bucket,
    pub stacked: bool,
}

/// Ready to be drawn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chart {
    pub kind: ChartKind,
    pub axis: Axis,
    pub series: Vec<Series>,
    pub stacked: bool,
    pub unit: Unit,
    /// Limits of the vertical axis, if the values shouldn't decide.
    pub range: Option<(f64, f64)>,
    /// Lines start at zero as well, so that charts next to each other compare.
    pub from_zero: bool,
    pub x_name: String,
    pub y_name: String,
    /// What the user has to know to read it right: that rows were put
    /// together, or left out.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Axis {
    #[default]
    Number,
    /// Seconds since 1970, in the time zone the values were written in.
    Time,
    /// A place for each name. Positions of points count them.
    Names(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Series {
    pub name: String,
    /// Which of the colors, or [`OTHER`].
    pub color: usize,
    /// In the order of the axis, except for scattered points. No value makes
    /// a gap.
    pub points: Vec<(f64, Option<f64>)>,
}

impl Chart {
    pub fn is_empty(&self) -> bool {
        let mut points = self.series.iter().flat_map(|series| &series.points);
        !points.any(|(_, value)| value.is_some())
    }
}
