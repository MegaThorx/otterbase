use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    component::{
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogAction, DialogClose, DialogFooter},
        input::{Input, InputState},
    },
    prelude::*,
    *,
};

/// The buttons at the bottom of a dialog with a form. The right one, named
/// after what it does, calls the dialog's `on_ok`, as Enter does.
pub fn dialog_footer(ok: &'static str) -> DialogFooter {
    DialogFooter::new()
        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
        .child(DialogAction::new().child(Button::new("ok").label(ok).primary()))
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
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.update(cx, |input, cx| {
                input.focus(window, cx);
                let end = input.value().len();
                input.set_selected_range(0..end, cx);
            });
        }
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
}
