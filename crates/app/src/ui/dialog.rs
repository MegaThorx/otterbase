use gpui_kit::{
    component::{
        button::{Button, ButtonVariants as _},
        dialog::{DialogAction, DialogClose, DialogFooter},
    },
    prelude::*,
};

/// The buttons at the bottom of a dialog with a form. The right one, named
/// after what it does, calls the dialog's `on_ok`, as Enter does.
pub fn dialog_footer(ok: &'static str) -> DialogFooter {
    DialogFooter::new()
        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
        .child(DialogAction::new().child(Button::new("ok").label(ok).primary()))
}
