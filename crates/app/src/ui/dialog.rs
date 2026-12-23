use gpui_kit::{
    App, SharedString, Window,
    component::{
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::{DialogAction, DialogClose, DialogFooter},
    },
    div,
    prelude::*,
    px, relative,
};

/// The buttons at the bottom of a dialog with a form. The right one, named
/// after what it does, calls the dialog's `on_ok`, as Enter does.
pub fn dialog_footer(ok: &'static str) -> DialogFooter {
    DialogFooter::new()
        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
        .child(DialogAction::new().child(Button::new("ok").label(ok).primary()))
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
