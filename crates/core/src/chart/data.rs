use std::collections::HashMap;

use super::{ChartKind, ChartSpec, scale};
use crate::TypeCategory;

/// The rows of a result, column by column.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChartData {
    pub columns: Vec<ChartColumn>,
    pub rows: usize,
    /// The result has more rows than these.
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartColumn {
    pub name: String,
    pub values: Values,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Values {
    Number(Vec<Option<f64>>),
    /// Seconds since 1970, in the time zone they were written in.
    Time(Vec<Option<f64>>),
    /// Each name once, and which one a row has.
    Names {
        names: Vec<String>,
        rows: Vec<Option<u32>>,
    },
}

impl ChartData {
    /// Reads values as the server wrote them. Takes a while for many rows, so
    /// not on the interface's thread.
    pub fn read<'a>(
        columns: &[(String, TypeCategory)],
        rows: usize,
        cell: impl Fn(usize, usize) -> Option<&'a str>,
    ) -> Self {
        let read = |(ix, (name, category)): (usize, &(String, TypeCategory))| {
            let cells = || (0..rows).map(|row| cell(row, ix));
            let number = |text: &str| {
                let number: f64 = text.parse().ok()?;
                number.is_finite().then_some(number)
            };
            let first = cells().flatten().next();
            let values = match (category, first) {
                (TypeCategory::Number, None) => Values::Number(vec![None; rows]),
                (TypeCategory::Number, Some(first)) if first.parse::<f64>().is_ok() => {
                    Values::Number(cells().map(|text| number(text?)).collect())
                }
                (TypeCategory::DateTime, Some(first)) if scale::parse_time(first).is_some() => {
                    Values::Time(cells().map(|text| scale::parse_time(text?)).collect())
                }
                _ => {
                    let mut known: HashMap<&str, u32> = HashMap::new();
                    let mut names = Vec::new();
                    let mut place = |text| {
                        *known.entry(text).or_insert_with(|| {
                            names.push(text.to_owned());
                            names.len() as u32 - 1
                        })
                    };
                    let rows = cells().map(|text| text.map(&mut place)).collect();
                    Values::Names { names, rows }
                }
            };
            ChartColumn {
                name: name.clone(),
                values,
            }
        };
        Self {
            columns: columns.iter().enumerate().map(read).collect(),
            rows,
            has_more: false,
        }
    }

    pub fn numbers(&self) -> Vec<usize> {
        self.places(|values| matches!(values, Values::Number(_)))
    }

    fn places(&self, fits: impl Fn(&Values) -> bool) -> Vec<usize> {
        let columns = self.columns.iter().enumerate();
        let fitting = columns.filter(|(_, column)| fits(&column.values));
        fitting.map(|(ix, _)| ix).collect()
    }

    /// What one probably wants to see.
    pub fn suggest(&self) -> ChartSpec {
        let is_identifier = |ix: &usize| {
            let name = self.columns[*ix].name.to_lowercase();
            name == "id" || name.ends_with("_id")
        };
        let times = self.places(|values| matches!(values, Values::Time(_)));
        let names = self.places(|values| matches!(values, Values::Names { .. }));
        let numbers = self.numbers();
        let (ids, values): (Vec<_>, Vec<_>) = numbers.iter().copied().partition(is_identifier);
        // Text that is different in nearly every row names things, and text
        // that repeats groups them.
        let repeats = |ix: &&usize| match &self.columns[**ix].values {
            Values::Names { names, .. } => {
                (2..=super::MAX_SERIES).contains(&names.len()) && names.len() * 2 <= self.rows
            }
            _ => false,
        };
        if let Some(time) = times.first() {
            let group = names.iter().find(repeats).copied();
            return ChartSpec {
                kind: ChartKind::Line,
                x: Some(*time),
                y: match group {
                    Some(_) => values.into_iter().take(1).collect(),
                    None => values.into_iter().take(4).collect(),
                },
                group,
                ..ChartSpec::default()
            };
        }
        if let Some(name) = names.first() {
            let group = names[1..].iter().find(repeats).copied();
            return ChartSpec {
                kind: ChartKind::Bar,
                x: Some(*name),
                // Several could be of very different size.
                y: values.into_iter().take(1).collect(),
                group,
                ..ChartSpec::default()
            };
        }
        match values.as_slice() {
            [x, y, ..] if self.rows > 30 => ChartSpec {
                kind: ChartKind::Scatter,
                x: Some(*x),
                y: vec![*y],
                ..ChartSpec::default()
            },
            [x, y, ..] => ChartSpec {
                kind: ChartKind::Line,
                x: Some(ids.first().copied().unwrap_or(*x)),
                y: vec![if ids.is_empty() { *y } else { *x }],
                ..ChartSpec::default()
            },
            [y] => ChartSpec {
                kind: ChartKind::Bar,
                x: ids.first().copied(),
                y: vec![*y],
                ..ChartSpec::default()
            },
            [] => ChartSpec {
                y: ids.into_iter().take(1).collect(),
                ..ChartSpec::default()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(columns: &[(&str, TypeCategory)], rows: &[&[Option<&'static str>]]) -> ChartData {
        let columns: Vec<_> = columns
            .iter()
            .map(|(name, category)| ((*name).to_owned(), *category))
            .collect();
        ChartData::read(&columns, rows.len(), |row, column| rows[row][column])
    }

    #[test]
    fn reads_types() {
        let data = data(
            &[
                ("n", TypeCategory::Number),
                ("at", TypeCategory::DateTime),
                ("time", TypeCategory::DateTime),
                ("text", TypeCategory::Text),
            ],
            &[
                &[Some("1.5"), Some("1970-01-02"), Some("12:00:00"), Some("a")],
                &[None, None, None, Some("b")],
                &[Some("NaN"), Some("infinity"), Some("13:00:00"), Some("a")],
            ],
        );
        assert_eq!(
            data.columns[0].values,
            Values::Number(vec![Some(1.5), None, None])
        );
        assert_eq!(
            data.columns[1].values,
            Values::Time(vec![Some(86400.), None, None])
        );
        assert!(matches!(&data.columns[2].values, Values::Names { names, .. } if names.len() == 2));
        assert!(matches!(&data.columns[3].values, Values::Names { rows, .. }
            if *rows == [Some(0), Some(1), Some(0)]));
    }

    #[test]
    fn suggests_what_fits() {
        let row: &[Option<&'static str>] = &[Some("1"), Some("2024-01-01"), Some("5"), Some("x")];
        let (id, at, number, text) = (
            ("id", TypeCategory::Number),
            ("at", TypeCategory::DateTime),
            ("total", TypeCategory::Number),
            ("name", TypeCategory::Text),
        );
        let all = data(&[id, at, number, text], &[row, row]).suggest();
        assert_eq!(
            (all.kind, all.x, all.y),
            (ChartKind::Line, Some(1), vec![2])
        );
        let named = data(&[text, number], &[&[Some("x"), Some("1")]]).suggest();
        assert_eq!(
            (named.kind, named.x, named.y),
            (ChartKind::Bar, Some(0), vec![1])
        );
        assert_eq!(data(&[], &[]).suggest(), ChartSpec::default());
    }
}
