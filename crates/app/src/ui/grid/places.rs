//! For views that show the same rows in another way, such as a map.

use gpui_kit::{App, Context};
use otterbase_core::data::EditTarget;

use super::{GridView, edits::RowId, selection::Unit};

/// So many rows are read again with one statement.
const AT_ONCE: usize = 50;

impl GridView {
    /// Selects whole rows and brings the first one into view.
    pub fn select_rows(&mut self, rows: &[RowId], cx: &mut Context<Self>) {
        // Whatever is being typed would end up in another row.
        if self.is_editing(cx) {
            return;
        }
        let model = self.model(cx);
        let mut places: Vec<_> = rows.iter().filter_map(|row| model.place(*row)).collect();
        places.sort_unstable();
        self.change_grid(cx, |grid| {
            grid.selection.clear();
            for (ix, row) in places.iter().enumerate() {
                match ix {
                    0 => grid.selection.select(Unit::Rows, *row, 0),
                    _ => grid.selection.add(Unit::Rows, *row, 0),
                }
            }
        });
        if let Some(first) = places.first() {
            self.reveal(*first, 0, cx);
        }
    }

    /// Reads values again of which only the start was read, without a change
    /// to the grid. `None` if these rows can't be found again. The answer has
    /// only those that are still there.
    pub fn whole_values(
        &self,
        rows: &[RowId],
        column: usize,
        cx: &App,
    ) -> Option<impl Future<Output = Result<Vec<(RowId, String)>, String>> + use<>> {
        let source = self.source.clone()?;
        let EditTarget { name, .. } = source.finder.as_ref()?;
        let (dialect, locator) = (source.dialect, source.locator());
        let table = dialect.qualified_name(&name.schema, &name.name);
        let value = dialect.quote_identifier(source.columns.get(column)?.as_deref()?);
        let model = self.model(cx).clone();
        let rows = rows.to_vec();
        Some(async move {
            let finder = source.finder.as_ref().ok_or("The table is gone.")?;
            let session = source.worker.session().await?;
            let mut found = Vec::with_capacity(rows.len());
            for rows in rows.chunks(AT_ONCE) {
                let selects = rows.iter().enumerate().filter_map(|(ix, row)| {
                    let RowId::Read(number) = row else {
                        return None;
                    };
                    let values = locator.iter().map(|(name, column)| {
                        let value = model.original(*number, *column);
                        (name.clone(), value.map(str::to_owned))
                    });
                    let filter = finder.locate(&values.collect::<Vec<_>>(), dialect);
                    Some(format!(
                        "select {ix} as ix, {value} as shape from {table} where {filter}"
                    ))
                });
                let sql = selects.collect::<Vec<_>>().join("\nunion all\n");
                if sql.is_empty() {
                    continue;
                }
                let answer = session.fetch(&sql).await.map_err(|error| error.message)?;
                for row in answer.iter() {
                    let ix = row.string(0).and_then(|ix| ix.parse::<usize>().ok());
                    let id = ix.and_then(|ix| rows.get(ix));
                    if let Some((id, value)) = id.copied().zip(row.string(1)) {
                        found.push((id, value));
                    }
                }
            }
            Ok(found)
        })
    }
}
