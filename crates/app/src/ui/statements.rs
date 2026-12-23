//! How the history and the log show a statement.

use gpui_kit::{
    component::{ActiveTheme as _, h_flex, v_flex},
    prelude::*,
    *,
};

/// More text than this isn't shown, as laying it out takes too long.
const MAX_SHOWN: usize = 5_000;

#[derive(Debug, Clone)]
pub struct StatementRow {
    /// Without line breaks.
    pub sql: SharedString,
    /// When, where, how long.
    pub details: SharedString,
    pub failed: bool,
}

/// All rows have the same height, as `uniform_list` wants.
pub fn statement_row(ix: usize, row: &StatementRow, selected: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    v_flex()
        .id(ix)
        .w_full()
        .h(px(42.))
        .px_2()
        .justify_center()
        .border_b_1()
        .border_color(theme.border.opacity(0.5))
        .when(selected, |this| this.bg(theme.list_active))
        .when(!selected, |this| {
            this.hover(|this| this.bg(theme.list_hover))
        })
        .child(
            div()
                .w_full()
                .truncate()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .child(row.sql.clone()),
        )
        .child(
            h_flex()
                .w_full()
                .gap_1p5()
                .text_xs()
                .text_color(theme.muted_foreground)
                .when(row.failed, |this| {
                    this.child(
                        div()
                            .size_1p5()
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(theme.danger),
                    )
                })
                .child(div().min_w_0().truncate().child(row.details.clone())),
        )
}

/// The whole statement, and what went wrong.
pub fn statement_details(sql: &str, error: Option<&str>, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let end = sql.floor_char_boundary(MAX_SHOWN);
    let mut text = sql[..end].to_owned();
    if end < sql.len() {
        text.push('…');
    }
    v_flex()
        .id("details")
        .flex_shrink_0()
        .h(px(140.))
        .p_2()
        .gap_2()
        .overflow_y_scroll()
        .border_t_1()
        .border_color(theme.border)
        .text_xs()
        .children(error.map(|error| div().text_color(theme.danger).child(error.to_owned())))
        .child(
            div()
                .font_family(theme.mono_font_family.clone())
                .child(text),
        )
}
