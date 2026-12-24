//! The rows on the screen as other features take them along.

use gpui_kit::App;
use otterbase_core::{
    RowBatch,
    catalog::Generated,
    data::{OutputColumn, SqlTarget},
};

use super::{GridView, edits::RowId, model::Model};

/// A cheap snapshot of the rows and columns on the screen, for work on another
/// thread. Changes that aren't saved are in it, as they are on the screen.
#[derive(Clone)]
pub struct LoadedRows {
    model: Model,
    rows: Vec<RowId>,
    /// From left to right.
    columns: Vec<usize>,
    /// Those that `INSERT` can write.
    written: Vec<usize>,
    pub target: SqlTarget,
    /// Whether the result has more rows than were read.
    pub has_more: bool,
}

/// So many rows are in one batch at most.
const BATCH: usize = 1024;

impl GridView {
    /// `None` if there is no result.
    pub fn loaded_rows(&self, cx: &App) -> Option<LoadedRows> {
        let (grid, model) = (self.grid(cx), self.model(cx));
        if model.columns.is_empty() {
            return None;
        }
        let columns: Vec<_> = model.shown.iter().map(|shown| shown.column).collect();
        let source = self.source.as_ref();
        let generated = |column: usize| source?.column(column).map(|known| &known.generated);
        let is_computed = |column: usize| {
            matches!(
                generated(column),
                Some(Generated::Stored(_) | Generated::Virtual(_))
            )
        };
        let mut target = SqlTarget::new(source.map(|s| s.table().clone()).unwrap_or_default());
        target.overrides_identity = columns
            .iter()
            .any(|column| generated(*column) == Some(&Generated::IdentityAlways));
        Some(LoadedRows {
            rows: (0..model.rows())
                .filter_map(|row| model.row_id(row))
                .collect(),
            written: columns
                .iter()
                .copied()
                .filter(|c| !is_computed(*c))
                .collect(),
            columns,
            target,
            has_more: grid.is_waiting_for_more(),
            model: model.clone(),
        })
    }
}

impl LoadedRows {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether only the start of some value was read. This looks at all rows.
    pub fn is_cut(&self) -> bool {
        self.model.cut_flags.is_some()
            && self.rows.iter().any(|row| {
                let mut columns = self.columns.iter();
                columns.any(|column| self.model.is_cut(*row, *column))
            })
    }

    /// Leaves out columns that the server computes, which can't be inserted.
    pub fn without_computed(mut self) -> Self {
        self.columns.clone_from(&self.written);
        self
    }

    pub fn first(mut self, rows: usize) -> Self {
        self.rows.truncate(rows);
        self
    }

    pub fn columns(&self) -> Vec<OutputColumn> {
        let columns = self.columns.iter();
        columns
            .map(|column| self.model.output_column(*column))
            .collect()
    }

    pub fn batches(self) -> impl Iterator<Item = RowBatch> + Send {
        let mut at = 0;
        std::iter::from_fn(move || {
            let rows = self.rows[at..].iter().take(BATCH);
            let cells = rows.map(|row| {
                let columns = self.columns.iter();
                columns.map(|column| self.model.cell(*row, *column).text())
            });
            let batch = RowBatch::from_rows(self.columns.len(), cells);
            at += batch.rows();
            (batch.rows() > 0).then_some(batch)
        })
    }
}
