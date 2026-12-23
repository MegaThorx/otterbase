use std::cell::Cell;

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        input::{Input, InputState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::Password;
use uuid::Uuid;

use crate::{state::State, ui};

/// Asks for a password after the server refused, and tries again.
pub fn ask(id: Uuid, reason: &str, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| InputState::new(window, cx).masked(true));
    let title = format!("Password for {}", super::name(id, cx));
    let reason = SharedString::from(reason.to_owned());
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        let entered = input.clone();
        let body = v_flex()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(reason.clone()),
            )
            .child(Input::new(&input).aria_label("Password"));
        dialog
            .title(title.clone())
            .w(px(420.))
            .child(body)
            .footer(ui::dialog_footer("Connect"))
            .on_ok(move |_, _, cx| {
                let password = Password::new(entered.read(cx).value().to_string());
                let connections = State::global(cx).connections.clone();
                connections.update(cx, |connections, cx| {
                    connections.open_with_password(id, password, cx);
                });
                true
            })
    });
}
