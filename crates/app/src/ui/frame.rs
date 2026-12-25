//! What pages are made of: bars, fields, the sheet they lie on, and lists.

use gpui_kit::{
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        Icon, h_flex,
        input::{Input, InputState},
        v_flex,
    },
    prelude::*,
    *,
};

use super::{ActiveLook as _, Letters as _, Observed, size};

/// The bar at the top of a page. What it does goes on the left, how it does it
/// on the right, after a [`gap`].
pub fn bar() -> Div {
    h_flex()
        .flex_shrink_0()
        .w_full()
        .min_h(size(48.))
        .px(size(12.))
        .gap(size(6.))
}

/// Pushes what follows to the end of a row.
pub fn gap() -> Div {
    div().flex_1().min_w_0()
}

/// A line of text to fill in.
pub fn field(state: &Entity<InputState>, cx: &App) -> Input {
    Input::new(state).bg(cx.look().field)
}

/// A field that searches or filters.
pub fn search_field(state: &Entity<InputState>, cx: &App) -> Input {
    let icon = Icon::new(IconName::Search)
        .size(size(16.))
        .text_color(cx.look().quiet);
    field(state, cx).prefix(icon).cleanable(true)
}

/// A label and its field, below others of the same kind.
#[allow(dead_code, reason = "for the pages")]
pub fn form_row(label: impl Into<SharedString>, field: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .w_full()
        .gap(size(14.))
        .body()
        .child(
            div()
                .flex_shrink_0()
                .w(size(130.))
                .text_color(cx.look().quiet)
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().child(field))
}

/// Something set apart from the page it lies on.
#[allow(dead_code, reason = "for the pages")]
pub fn card(cx: &App) -> Div {
    v_flex()
        .p(size(16.))
        .gap(size(10.))
        .rounded(size(16.))
        .bg(cx.look().window)
}

/// The names of the columns above a list that isn't a grid. Put
/// [`list_row`]s below it.
pub fn list_head(cx: &App) -> Div {
    let look = cx.look();
    h_flex()
        .flex_shrink_0()
        .w_full()
        .h(size(30.))
        .px(size(10.))
        .gap(size(10.))
        .bg(look.window)
        .text_color(look.quiet)
        .title_font()
        .text_size(size(12.5))
}

pub fn list_row(id: impl Into<ElementId>, chosen: bool, cx: &App) -> Observed {
    let look = *cx.look();
    h_flex()
        .id(id)
        .test_support()
        .w_full()
        .min_h(size(30.))
        .px(size(10.))
        .gap(size(10.))
        .body()
        .border_b_1()
        .border_color(look.row_line)
        .when(chosen, |this| this.bg(look.chosen))
        .when(!chosen, |this| {
            this.hover(move |this| this.bg(look.chosen.opacity(0.35)))
        })
}

/// Rounds the corners of a page. What is on it is only cut off straight, so
/// this covers the corners with the color around it. It goes last.
pub fn round_corners(radius: f32, around: Hsla) -> impl IntoElement {
    let corner = |path: &'static str| {
        svg()
            .path(path)
            .absolute()
            .size(size(radius))
            .text_color(around)
    };
    div()
        .absolute()
        .inset_0()
        .child(corner("corners/top-left.svg").top_0().left_0())
        .child(corner("corners/top-right.svg").top_0().right_0())
        .child(corner("corners/bottom-right.svg").bottom_0().right_0())
        .child(corner("corners/bottom-left.svg").bottom_0().left_0())
}
