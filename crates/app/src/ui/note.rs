//! SQL to read, and lines about something that needs attention.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
    },
    prelude::*,
    *,
};

/// SQL to read, not to edit.
pub fn code_block(code: SharedString, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    div()
        .id("code")
        .w_full()
        .max_h(px(180.))
        .overflow_y_scroll()
        .p_2()
        .rounded(theme.radius)
        .bg(theme.muted)
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .child(code)
}

/// A line above a view about something that isn't as it should be.
pub fn banner(text: impl Into<SharedString>, is_error: bool, cx: &App) -> AnyElement {
    banner_with(
        text,
        is_error,
        None::<gpui_kit::component::button::Button>,
        cx,
    )
}

/// The same with something to do about it.
pub fn banner_with(
    text: impl Into<SharedString>,
    is_error: bool,
    action: impl Into<Option<gpui_kit::component::button::Button>>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let action = action.into();
    let (color, icon) = match is_error {
        true => (theme.danger, IconName::CircleX),
        false => (theme.info, IconName::Info),
    };
    h_flex()
        .flex_shrink_0()
        .px_3()
        .py_1p5()
        .gap_2()
        .map(|this| match action.is_some() {
            true => this.items_center(),
            false => this.items_start(),
        })
        .text_sm()
        .bg(color.opacity(0.1))
        .border_b_1()
        .border_color(color.opacity(0.3))
        .child(
            gpui_kit::component::Icon::new(icon)
                .small()
                .mt_0p5()
                .text_color(color),
        )
        .child(div().flex_1().min_w_0().child(text.into()))
        .children(action)
        .into_any_element()
}

pub fn copy_button(id: impl Into<ElementId>, text: String) -> Button {
    Button::new(id)
        .icon(IconName::Copy)
        .xsmall()
        .ghost()
        .tooltip("Copy")
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        })
}
