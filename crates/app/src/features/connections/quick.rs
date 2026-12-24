//! Opens a pasted URL at once, without saving anything.

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{ConnectError, driver, parse_url};
use uuid::Uuid;

use super::files;
use crate::ui;

/// Opens a connection that is gone after this run, unless the user saves it.
pub fn open(url: &str, cx: &mut App) -> Result<Uuid, ConnectError> {
    let (params, credentials) = parse_url(url)?;
    Ok(files::connect(params, credentials, cx))
}

struct QuickOpen {
    url: Entity<InputState>,
    error: Option<SharedString>,
}

pub fn show(window: &mut Window, cx: &mut App) {
    // Only what is surely meant. Anything else on the clipboard is private.
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .map(|text| text.trim().to_owned())
        .filter(|text| text.len() < 4096 && driver::by_url(text).is_some())
        .filter(|text| parse_url(text).is_ok());
    let form = cx.new(|cx| QuickOpen {
        url: cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("postgres://user@localhost:5432/database")
                .default_value(copied.unwrap_or_default())
        }),
        error: None,
    });
    let url = form.read(cx).url.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let submitted = form.clone();
        dialog
            .title("Open a database URL")
            .w(px(560.))
            .child(form.clone())
            .footer(ui::dialog_footer("Connect"))
            .on_ok(move |_, _, cx| {
                let url = submitted.read(cx).url.read(cx).value();
                let opened = open(&url, cx);
                submitted.update(cx, |form, cx| {
                    form.error = opened.as_ref().err().map(|e| e.message.clone().into());
                    cx.notify();
                });
                opened.is_ok()
            })
    });
    url.update(cx, |url, cx| url.focus(window, cx));
    ui::hold_focus(window, cx);
}

impl QuickOpen {
    /// Files that were open before.
    fn recent(&self, cx: &mut Context<Self>) -> Option<Div> {
        let recent = files::recent(cx);
        if recent.is_empty() {
            return None;
        }
        let entries = recent.into_iter().enumerate().map(|(ix, path)| {
            let (name, folder) = files::name_and_folder(&path);
            let muted = cx.theme().muted_foreground;
            let row = h_flex()
                .w_full()
                .gap_2()
                .child(div().flex_shrink_0().child(name))
                .child(div().min_w_0().truncate().text_color(muted).child(folder));
            Button::new(("recent", ix))
                .ghost()
                .small()
                .w_full()
                .child(row)
                .on_click(cx.listener(move |_, _, window, cx| {
                    window.close_dialog(cx);
                    files::open(&[path.clone().into()], window, cx);
                }))
        });
        let list = v_flex().children(entries.collect::<Vec<_>>());
        Some(v_flex().gap_1().child("Recent files").child(list))
    }
}

impl Render for QuickOpen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let recent = self.recent(cx);
        let theme = cx.theme();
        v_flex()
            .gap_2()
            .text_sm()
            .child(Input::new(&self.url).aria_label("Database URL"))
            .child(div().text_color(theme.muted_foreground).child(
                "A URL such as postgres://, mysql://, or jdbc:…, or host=… dbname=…, or the path \
                 of a database file. The connection isn't saved unless you save it later.",
            ))
            .children(recent)
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_color(theme.danger).child(error)),
            )
    }
}
