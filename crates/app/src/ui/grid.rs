use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _,
        table::{Column, TableDelegate, TableState},
    },
    *,
};
use otterbase_core::{ColumnInfo, Query, RowBatch, TypeCategory};

/// Long values are cut in the grid, so one huge cell can't slow down drawing.
const MAX_CELL_CHARS: usize = 200;

/// The rows of one result set, kept in the compact form they arrived in.
#[derive(Default)]
pub struct ResultGrid {
    columns: Vec<Column>,
    batches: Vec<RowBatch>,
    /// Index of the first row of each batch.
    starts: Vec<usize>,
    rows: usize,
    /// Set while the server holds more rows back.
    more: Option<Rc<Query>>,
    message: SharedString,
}

impl ResultGrid {
    pub fn start(&mut self, columns: &[ColumnInfo]) {
        *self = Self::default();
        self.columns = std::iter::once(
            Column::new("#", "")
                .width(px(76.))
                .fixed_left()
                .text_right()
                .movable(false)
                .selectable(false),
        )
        .chain(columns.iter().enumerate().map(|(ix, info)| {
            let width = (info.name.chars().count() as f32 * 9. + 32.).clamp(140., 320.);
            let column = Column::new(format!("c{ix}"), info.name.clone())
                .width(px(width))
                .movable(false);
            match info.category {
                TypeCategory::Number => column.text_right(),
                _ => column,
            }
        }))
        .collect();
    }

    pub fn show_message(&mut self, message: impl Into<SharedString>) {
        *self = Self {
            message: message.into(),
            ..Self::default()
        };
    }

    pub fn push(&mut self, batch: RowBatch) {
        self.starts.push(self.rows);
        self.rows += batch.rows();
        self.batches.push(batch);
    }

    pub fn set_more(&mut self, query: Option<Rc<Query>>) {
        self.more = query;
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    fn cell(&self, row: usize, column: usize) -> Option<&str> {
        let batch = self.starts.partition_point(|start| *start <= row) - 1;
        self.batches[batch].cell(row - self.starts[batch], column)
    }
}

/// One line of at most [`MAX_CELL_CHARS`] characters.
fn preview(text: &str) -> SharedString {
    let end = text.char_indices().nth(MAX_CELL_CHARS).map(|(ix, _)| ix);
    let short = &text[..end.unwrap_or(text.len())];
    let mut line = if short.contains(char::is_control) {
        short.replace(char::is_control, " ")
    } else {
        short.to_owned()
    };
    if end.is_some() {
        line.push('…');
    }
    line.into()
}

impl TableDelegate for ResultGrid {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows
    }

    fn column(&self, ix: usize, _: &App) -> Column {
        self.columns[ix].clone()
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let cell = div().w_full().truncate();
        if column == 0 {
            return cell
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from((row + 1).to_string()));
        }
        match self.cell(row, column - 1) {
            Some(text) => cell.child(preview(text)),
            None => cell
                .text_color(cx.theme().muted_foreground)
                .italic()
                .child("NULL"),
        }
    }

    fn cell_text(&self, row: usize, column: usize, _: &App) -> String {
        match column {
            0 => (row + 1).to_string(),
            _ => self.cell(row, column - 1).unwrap_or_default().to_owned(),
        }
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .p_4()
            .text_color(cx.theme().muted_foreground)
            .child(self.message.clone())
    }

    fn has_more(&self, _: &App) -> bool {
        self.more.is_some()
    }

    fn load_more_threshold(&self) -> usize {
        2_000
    }

    fn load_more(&mut self, _: &mut Window, _: &mut Context<TableState<Self>>) {
        if let Some(query) = self.more.take() {
            query.fetch_more();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::preview;

    #[test]
    fn previews_are_one_short_line() {
        assert_eq!(preview("a\nb\tc"), "a b c");
        assert_eq!(preview(&"🦦".repeat(200)), "🦦".repeat(200));
        assert_eq!(preview(&"🦦".repeat(201)), format!("{}…", "🦦".repeat(200)));
    }
}
