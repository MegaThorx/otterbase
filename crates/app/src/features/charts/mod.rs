//! Charts of the rows in a grid.

mod view;

use gpui_kit::{App, Window};
use otterbase_core::TypeCategory;
use uuid::Uuid;

use self::view::ChartDocument;
use crate::{
    features::{query::QueryEditor, table_data::TableData},
    registry::{Command, Document as _, Menu, Registry, Saved},
    shell,
    ui::{Results, grid},
};

pub fn register(registry: &mut Registry) {
    registry.document::<ChartDocument>();
    registry.command(
        Command::new("chart.open", "Show as chart", open)
            .menu(Menu::Data, "4 chart")
            .enabled(|cx| {
                let grid = grid::current(cx);
                grid.is_some_and(|grid| !grid.read(cx).snapshot(cx).columns.is_empty())
            }),
    );
}

/// Draws the rows that are on the screen, as they are filtered there.
fn open(window: &mut Window, cx: &mut App) {
    let Some(grid) = grid::current(cx) else {
        return;
    };
    let statement = |results: &Results, connection: Option<Uuid>| {
        // The groups of a result, for example, come from no statement.
        (results.grid == grid).then(|| (connection, results.statement()))
    };
    let found = match shell::active::<QueryEditor>(cx) {
        Some(editor) => {
            let editor = editor.read(cx);
            statement(editor.results.read(cx), editor.connection())
        }
        None => shell::active::<TableData>(cx).and_then(|table| {
            let table = table.read(cx);
            statement(table.results.read(cx), table.connection())
        }),
    };
    let (connection, (sql, columns)) = found.unwrap_or_default();
    let model = grid.read(cx).snapshot(cx);
    let has_more = grid.read(cx).has_more(cx);
    let saved = Saved {
        connection,
        text: sql,
        state: view::state(columns),
    };
    let count = columns.unwrap_or(model.columns.len());
    let columns: Vec<(String, TypeCategory)> = model
        .columns
        .iter()
        .take(count)
        .map(|column| (column.key.to_string(), column.info.category))
        .collect();
    let chart = shell::open::<ChartDocument>(saved, window, cx);
    chart.update(cx, |chart, cx| {
        chart.read(cx, move || {
            let cell = |row, column| {
                let row = model.row_id(row)?;
                model.cell(row, column).text()
            };
            let mut data = otterbase_core::chart::ChartData::read(&columns, model.rows(), cell);
            data.has_more = has_more;
            data
        });
    });
}
