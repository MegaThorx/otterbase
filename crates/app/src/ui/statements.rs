//! The table of statements in the history, and all of one below it.

use gpui_kit::{
    component::{ActiveTheme as _, v_flex},
    prelude::*,
    *,
};

use super::{ActiveLook as _, Letters as _, Observed, list_head, list_row, size};

/// More text than this isn't shown, as laying it out takes too long.
const MAX_SHOWN: usize = 5_000;

#[derive(Debug, Clone)]
pub struct StatementRow {
    pub time: SharedString,
    pub connection: SharedString,
    pub took: SharedString,
    /// Empty if it returned none.
    pub rows: SharedString,
    /// Without line breaks.
    pub sql: SharedString,
    /// Who sent it, where that isn't always the user.
    pub from: Option<&'static str>,
    pub failed: bool,
}

fn cells(row: &StatementRow, code: Option<SharedString>, failed: Option<Hsla>) -> Vec<Div> {
    let cell = |width: f32, text: &SharedString| {
        div()
            .flex_shrink_0()
            .w(size(width))
            .truncate()
            .child(text.clone())
    };
    let sql = div()
        .flex_1()
        .min_w_0()
        .truncate()
        .pl(size(10.))
        .when_some(code, |this, font| this.font_family(font).small_text())
        .child(row.sql.clone());
    let rows = cell(80., &row.rows)
        .text_right()
        .when_some(failed, |this, color| this.text_color(color));
    let mut cells = vec![
        cell(120., &row.time),
        cell(150., &row.connection),
        cell(70., &row.took).text_right(),
        rows,
        sql,
    ];
    cells.extend(row.from.map(|from| cell(90., &from.into())));
    cells
}

/// Goes above the rows.
pub fn statement_head(with_from: bool, cx: &App) -> impl IntoElement + use<> {
    let names = StatementRow {
        time: "Time".into(),
        connection: "Connection".into(),
        took: "Took".into(),
        rows: "Rows".into(),
        sql: "Statement".into(),
        from: with_from.then_some("From"),
        failed: false,
    };
    list_head(cx).children(cells(&names, None, None))
}

/// All rows have the same height, as `uniform_list` wants.
pub fn statement_row(ix: usize, row: &StatementRow, selected: bool, cx: &App) -> Observed {
    let code = cx.theme().mono_font_family.clone();
    let failed = row.failed.then_some(cx.look().danger);
    list_row(ix, selected, cx)
        .h(size(30.))
        .children(cells(row, Some(code), failed))
}

/// The whole statement, and what went wrong.
pub fn statement_details(sql: &str, error: Option<&str>, cx: &App) -> impl IntoElement + use<> {
    let look = cx.look();
    let end = sql.floor_char_boundary(MAX_SHOWN);
    let mut text = sql[..end].to_owned();
    if end < sql.len() {
        text.push('…');
    }
    v_flex()
        .id("details")
        .flex_shrink_0()
        .max_h(size(120.))
        .px(size(14.))
        .py(size(10.))
        .gap(size(8.))
        .overflow_y_scroll()
        .bg(look.window)
        .small_text()
        .children(error.map(|error| div().text_color(look.danger).child(error.to_owned())))
        .child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .child(text),
        )
}
