use std::{collections::HashMap, hash::BuildHasher as _};

use serde::{Deserialize, Serialize};

use super::{Summarizer, Summary, TableColumn};
use crate::{Dialect, RowBatch, TypeCategory};

/// How rows are put together into groups. Each group also gets its number of
/// rows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grouping {
    pub by: Vec<String>,
    pub aggregates: Vec<Aggregate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aggregate {
    pub function: Function,
    pub column: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Function {
    /// Values that aren't NULL.
    Count,
    Distinct,
    Sum,
    Average,
    Min,
    Max,
}

impl Function {
    pub const ALL: [Self; 6] = [
        Self::Count,
        Self::Distinct,
        Self::Sum,
        Self::Average,
        Self::Min,
        Self::Max,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Distinct => "distinct",
            Self::Sum => "sum",
            Self::Average => "average",
            Self::Min => "min",
            Self::Max => "max",
        }
    }

    pub fn suits(self, category: TypeCategory) -> bool {
        match self {
            Self::Count | Self::Distinct => true,
            Self::Sum | Self::Average => category == TypeCategory::Number,
            Self::Min | Self::Max => matches!(
                category,
                TypeCategory::Number | TypeCategory::DateTime | TypeCategory::Text
            ),
        }
    }

    fn of(self, summary: Summary) -> Option<String> {
        match self {
            Self::Count => Some((summary.cells - summary.nulls).to_string()),
            Self::Distinct => Some(summary.distinct.to_string()),
            Self::Sum => summary.sum.map(|sum| sum.to_string()),
            Self::Average => summary.average.map(|average| average.to_string()),
            Self::Min => summary.min,
            Self::Max => summary.max,
        }
    }
}

impl Aggregate {
    /// Such as `sum of price`.
    pub fn title(&self) -> String {
        format!("{} of {}", self.function.title(), self.column)
    }

    pub(super) fn sql(&self, columns: &[TableColumn], dialect: &dyn Dialect) -> String {
        let column = dialect.quote_identifier(&self.column);
        match self.function {
            Function::Count => format!("count({column})"),
            // Works for types without an equality, too.
            Function::Distinct => {
                let known = columns.iter().find(|known| known.name == self.column);
                let type_name = known.map_or("", |known| &known.type_name);
                format!("count(distinct {})", dialect.printed(&column, type_name))
            }
            Function::Sum => format!("sum({column})"),
            Function::Average => format!("avg({column})"),
            Function::Min => format!("min({column})"),
            Function::Max => format!("max({column})"),
        }
    }
}

/// Groups loaded rows, the largest group first. `by` and the columns of the
/// aggregates are places in `rows`, whose cells come with `categories`. Each
/// new row has the values of the group, its size, and the aggregates.
///
/// Values belong together if their text is the same, so `1.0` and `1.00`
/// don't.
pub fn group_rows<'a, F>(
    rows: usize,
    cell: F,
    categories: &[TypeCategory],
    by: &[usize],
    aggregates: &[(Function, usize)],
) -> RowBatch
where
    F: Fn(usize, usize) -> Option<&'a str>,
{
    struct Group<'a> {
        first: usize,
        rows: usize,
        summaries: Vec<Summarizer<'a>>,
    }
    let hasher = std::hash::RandomState::new();
    // Rows of groups with the same hash; the key itself isn't stored.
    let mut places: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut groups: Vec<Group<'a>> = Vec::new();
    for row in 0..rows {
        let hash = hasher.hash_one(by.iter().map(|ix| cell(row, *ix)).collect::<Vec<_>>());
        let candidates = places.entry(hash).or_default();
        let known = candidates.iter().copied().find(|group| {
            let first = groups[*group].first;
            by.iter().all(|ix| cell(first, *ix) == cell(row, *ix))
        });
        let place = known.unwrap_or_else(|| {
            candidates.push(groups.len());
            groups.push(Group {
                first: row,
                rows: 0,
                summaries: aggregates.iter().map(|_| Summarizer::new()).collect(),
            });
            groups.len() - 1
        });
        let group = &mut groups[place];
        group.rows += 1;
        for (summary, (_, column)) in group.summaries.iter_mut().zip(aggregates) {
            summary.add(categories[*column], cell(row, *column));
        }
    }
    groups.sort_by_key(|group| (std::cmp::Reverse(group.rows), group.first));
    let mut batch = RowBatch::new(by.len() + 1 + aggregates.len());
    for group in groups {
        let count = group.rows.to_string();
        let results: Vec<_> = group
            .summaries
            .into_iter()
            .zip(aggregates)
            .map(|(summary, (function, _))| function.of(summary.finish()))
            .collect();
        let cells = by
            .iter()
            .map(|ix| cell(group.first, *ix))
            .chain([Some(count.as_str())])
            .chain(results.iter().map(Option::as_deref));
        if !batch.push_row(cells) {
            break;
        }
    }
    batch.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_loaded_rows() {
        let rows = [
            [Some("a"), Some("1.5")],
            [None, Some("2")],
            [Some("b"), None],
            [Some("a"), Some("0.1")],
            [Some(""), Some("7")],
            [None, Some("3")],
            [Some("a"), Some("1.5")],
        ];
        let batch = group_rows(
            rows.len(),
            |row, column| rows[row][column],
            &[TypeCategory::Text, TypeCategory::Number],
            &[0],
            &[
                (Function::Sum, 1),
                (Function::Distinct, 1),
                (Function::Max, 1),
            ],
        );
        let read = |row| (0..5).map(|ix| batch.cell(row, ix)).collect::<Vec<_>>();
        assert_eq!(batch.rows(), 4);
        assert_eq!(
            read(0),
            [Some("a"), Some("3"), Some("3.1"), Some("2"), Some("1.5")]
        );
        assert_eq!(read(1), [None, Some("2"), Some("5"), Some("2"), Some("3")]);
        assert_eq!(read(2), [Some("b"), Some("1"), None, Some("0"), None]);
        assert_eq!(read(3)[0], Some(""));
    }

    #[test]
    fn without_columns_there_is_one_group() {
        let batch = group_rows(3, |_, _| None, &[TypeCategory::Text], &[], &[]);
        assert_eq!((batch.rows(), batch.cell(0, 0)), (1, Some("3")));
    }
}
