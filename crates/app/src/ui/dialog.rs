use std::rc::Rc;

use gpui_kit::{
    component::{
        WindowExt as _,
        button::Button,
        checkbox::Checkbox,
        dialog::{DialogAction, DialogClose, DialogFooter},
        input::{Input, InputState},
    },
    prelude::*,
    *,
};

use super::{Letters as _, size};

/// The buttons at the bottom of a dialog with a form. The right one, named
/// after what it does, calls the dialog's `on_ok`, as Enter does.
pub fn dialog_footer(ok: &'static str) -> DialogFooter {
    footer(None, super::primary_button("ok", ok))
}

/// The same with one more button, which does something else with the form.
pub fn dialog_footer_with(other: Button, ok: &'static str) -> DialogFooter {
    footer(Some(other), super::primary_button("ok", ok))
}

/// For what can't be undone.
pub fn danger_footer(ok: impl Into<SharedString>) -> DialogFooter {
    footer(None, super::danger_button("ok", ok))
}

fn footer(other: Option<Button>, ok: Button) -> DialogFooter {
    let cancel = DialogClose::new().trigger(|button| {
        button
            .label("Cancel")
            .title_font()
            .rounded(px(16.))
            .h(size(32.))
            .px(size(14.))
    });
    DialogFooter::new()
        .child(cancel)
        .children(other)
        .child(DialogAction::new().child(ok))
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
    window.open_dialog(cx, move |dialog, _, _| {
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
