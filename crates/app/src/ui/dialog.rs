use std::rc::Rc;

use gpui_kit::{
    component::{
        WindowExt as _,
        button::Button,
        checkbox::Checkbox,
        dialog::{Dialog, DialogAction, DialogClose, DialogId},
        h_flex,
        input::{Input, InputState},
    },
    prelude::*,
    *,
};

use super::{ActiveLook as _, Letters as _, size};

/// Opens a dialog that looks as `docs/DESIGN.md` wants it. Use this instead of
/// what the toolkit has for it, together with one of the footers below.
pub fn open_dialog(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
) -> DialogId {
    window.open_dialog(cx, move |dialog, window, cx| {
        let dialog = dialog
            .pt(size(18.))
            .pb(size(20.))
            .px(size(24.))
            .rounded(size(20.));
        build(dialog, window, cx)
    })
}

/// The bottom of a dialog, see [`footer`].
#[derive(IntoElement)]
pub struct Footer(Vec<AnyElement>);

/// The bottom of a dialog, with nothing but “Cancel”. What is added goes to
/// the right of it.
pub fn footer() -> Footer {
    let cancel = DialogClose::new().trigger(|button| {
        button
            .label("Cancel")
            .title_font()
            .rounded(px(16.))
            .h(size(32.))
            .px(size(14.))
            .border_0()
    });
    // In a box of its own it doesn't grow.
    Footer(vec![div().child(cancel).into_any_element()])
}

impl Footer {
    /// Goes to the left end, such as a check to be made first.
    pub fn left(mut self, part: impl IntoElement) -> Self {
        let part = div().flex_1().min_w_0().child(part);
        self.0.insert(0, part.into_any_element());
        self
    }
}

impl ParentElement for Footer {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.0.extend(elements);
    }
}

impl RenderOnce for Footer {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        // Up to the edges, over what the dialog leaves free there.
        h_flex()
            .mx(size(-24.))
            .mb(size(-20.))
            .px(size(24.))
            .py(size(14.))
            .gap(size(8.))
            .justify_end()
            .rounded_b(size(19.))
            .bg(cx.look().window)
            .children(self.0)
    }
}

/// The buttons at the bottom of a dialog with a form. The right one, named
/// after what it does, calls the dialog's `on_ok`, as Enter does.
pub fn dialog_footer(ok: &'static str) -> Footer {
    with_buttons(None, super::primary_button("ok", ok))
}

/// The same with one more button, which does something else with the form.
pub fn dialog_footer_with(other: Button, ok: &'static str) -> Footer {
    with_buttons(Some(other), super::primary_button("ok", ok))
}

/// For what can't be undone. The label says what goes.
pub fn danger_footer(id: &'static str, ok: impl Into<SharedString>) -> Footer {
    with_buttons(None, super::danger_button(id, ok))
}

fn with_buttons(other: Option<Button>, ok: Button) -> Footer {
    footer()
        .children(other)
        .child(div().child(DialogAction::new().child(ok)))
}

/// A checkbox whose text isn't cut at the bottom, as that of the toolkit is.
pub fn checkbox(id: &'static str, label: &'static str) -> Checkbox {
    Checkbox::new(id)
        .accessibility_label(SharedString::from(label))
        .child(
            div()
                .text_sm()
                .line_height(relative(1.5))
                .mt(px(-2.))
                .child(label),
        )
}

/// Call this after opening a dialog and focusing its first input. A menu that
/// opened it gives the focus back to what had it before, but only after the
/// dialog is there. Without this, neither typing nor Escape reached the dialog.
pub fn hold_focus(window: &mut Window, cx: &mut App) {
    let Some(wanted) = window.focused(cx) else {
        return;
    };
    window.on_next_frame(move |window, cx| {
        if !wanted.contains_focused(window, cx) {
            wanted.focus(window, cx);
        }
    });
}

/// Asks for a line of text, such as a new name. Nothing happens if it is left
/// empty.
pub fn ask_text(
    title: impl Into<SharedString>,
    text: &str,
    ok: &'static str,
    done: impl Fn(String, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let title = title.into();
    let input = cx.new(|cx| InputState::new(window, cx).default_value(text.to_owned()));
    let done = Rc::new(done);
    let shown = input.clone();
    open_dialog(window, cx, move |dialog, _, _| {
        let (entered, done) = (input.clone(), done.clone());
        dialog
            .title(title.clone())
            .w(px(420.))
            .child(Input::new(&input).aria_label(title.clone()))
            .footer(dialog_footer(ok))
            .on_ok(move |_, window, cx| {
                let text = entered.read(cx).value().trim().to_owned();
                if !text.is_empty() {
                    done(text, window, cx);
                }
                true
            })
    });
    shown.update(cx, |input, cx| {
        input.focus(window, cx);
        let end = input.value().len();
        input.set_selected_range(0..end, cx);
    });
    hold_focus(window, cx);
}
