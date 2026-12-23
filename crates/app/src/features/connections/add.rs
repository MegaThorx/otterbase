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
use otterbase_core::{ConnectionProfile, parse_url};

use crate::{state::State, ui};

struct AddConnection {
    url: Entity<InputState>,
    name: Entity<InputState>,
    error: Option<SharedString>,
}

/// Asks for a URL, then saves and opens the connection.
pub fn show(window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| AddConnection {
        url: cx.new(|cx| {
            InputState::new(window, cx).placeholder("postgres://user@localhost:5432/database")
        }),
        name: cx.new(|cx| InputState::new(window, cx).placeholder("Same as the server")),
        error: None,
    });
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            let url = form.read(cx).url.clone();
            url.update(cx, |url, cx| url.focus(window, cx));
        }
        let submitted = form.clone();
        dialog
            .title("Add connection")
            .w(px(480.))
            .child(form.clone())
            .footer(ui::dialog_footer("Connect"))
            .on_ok(move |_, _, cx| submitted.update(cx, |form, cx| form.submit(cx)))
    });
}

impl AddConnection {
    /// Whether everything is fine and the dialog can close.
    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let (params, credentials) = match parse_url(&self.url.read(cx).value()) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.error = Some(error.message.into());
                cx.notify();
                return false;
            }
        };
        let mut profile = ConnectionProfile::new(params);
        let name = self.name.read(cx).value();
        if !name.trim().is_empty() {
            profile.name = name.trim().to_owned();
        }
        let id = profile.id;
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            connections.save(profile, cx);
            connections.set_active(id, cx);
            match credentials.password {
                Some(password) => connections.open_with_password(id, password, cx),
                None => drop(connections.open(id, cx)),
            }
        });
        true
    }
}

impl Render for AddConnection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = |text: &'static str| div().text_sm().child(text);
        v_flex()
            .gap_2()
            .child(label("Database URL"))
            .child(Input::new(&self.url).aria_label("Database URL"))
            .child(div().h_1())
            .child(label("Name"))
            .child(Input::new(&self.name).aria_label("Name"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("A password in the URL is kept until Otterbase quits, and isn't saved."),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_sm().text_color(cx.theme().danger).child(error)),
            )
    }
}
