//! SQL to read, and lines about something that needs attention.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
    },
    prelude::*,
    *,
};

use super::{ActiveLook as _, Letters as _, size};

/// SQL to read, not to edit.
pub fn code_block(code: SharedString, cx: &App) -> impl IntoElement + use<> {
    let look = cx.look();
    div()
        .id("code")
        .w_full()
        .max_h(px(180.))
        .overflow_y_scroll()
        .px(size(12.))
        .py(size(10.))
        .rounded(size(12.))
        .bg(look.field)
        .text_color(look.text)
        .font_family(cx.theme().mono_font_family.clone())
        .small_text()
        .child(code)
}

/// What a [`note`] is about.
#[allow(dead_code, reason = "for the pages")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    Info,
    Warning,
    Danger,
    Good,
}

/// Something to know, in a dialog or on a page.
pub fn note(kind: NoteKind, text: impl Into<SharedString>, cx: &App) -> Div {
    let look = cx.look();
    let (icon, color) = match kind {
        NoteKind::Info => (IconName::Info, look.info),
        NoteKind::Warning => (IconName::TriangleAlert, look.warning),
        NoteKind::Danger => (IconName::CircleAlert, look.danger),
        NoteKind::Good => (IconName::CircleCheck, look.success),
    };
    h_flex()
        .flex_shrink_0()
        .items_start()
        .px(size(12.))
        .py(size(10.))
        .gap(size(10.))
        .rounded(size(12.))
        .bg(look.window)
        .text_color(look.text)
        .body()
        .child(
            Icon::new(icon)
                .size(size(16.))
                .mt(size(2.))
                .flex_shrink_0()
                .text_color(color),
        )
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// A line above a view about something that isn't as it should be.
pub fn banner(text: impl Into<SharedString>, is_error: bool, cx: &App) -> AnyElement {
    banner_with(text, is_error, None::<Button>, cx)
}

/// The same with something to do about it.
pub fn banner_with(
    text: impl Into<SharedString>,
    is_error: bool,
    action: impl Into<Option<Button>>,
    cx: &App,
) -> AnyElement {
    let action = action.into();
    let kind = match is_error {
        true => NoteKind::Danger,
        false => NoteKind::Info,
    };
    // Around it, as it lies on the page and not at its edge.
    div()
        .flex_shrink_0()
        .w_full()
        .px(size(12.))
        .pb(size(8.))
        .child(
            note(kind, text, cx)
                .when(action.is_some(), |this| this.items_center().py(size(6.)))
                .children(action),
        )
        .into_any_element()
}

pub fn copy_button(id: impl Into<ElementId>, text: String) -> Button {
    crate::ui::button(id)
        .icon(IconName::Copy)
        .xsmall()
        .ghost()
        .tooltip("Copy")
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        })
}
