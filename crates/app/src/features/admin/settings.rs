//! How a database is set up, in plain words, and changing it.

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::Button,
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{DatabaseSetting, SettingChoice};

use super::{actions, poll::Poll, server::Server};
use crate::{state::notices, ui};

pub struct SettingsView {
    server: Entity<Server>,
    poll: Poll,
    settings: Vec<DatabaseSetting>,
}

impl SettingsView {
    pub fn new(server: Entity<Server>) -> Self {
        Self {
            server,
            poll: Poll::default(),
            settings: Vec::new(),
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.poll.restart();
        cx.notify();
    }

    /// Shows what a change does, and does it.
    fn ask(
        &self,
        title: &'static str,
        choice: SettingChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme();
            let (this, changed) = (this.clone(), choice.clone());
            dialog
                .title(format!("{title}: {}", choice.label))
                .w(px(520.))
                .child(
                    v_flex()
                        .gap_3()
                        .children(choice.note.map(|note| {
                            div()
                                .p_2()
                                .rounded(theme.radius)
                                .bg(theme.warning.opacity(0.12))
                                .text_sm()
                                .child(note)
                        }))
                        .child(ui::code_block(choice.sql.clone().into(), cx)),
                )
                .footer(ui::dialog_footer("Change"))
                .on_ok(move |_, _, cx| {
                    let sql = changed.sql.clone();
                    let _ = this.update(cx, |this, cx| this.change(sql, cx));
                    true
                })
        });
        ui::hold_focus(window, cx);
    }

    fn change(&mut self, sql: String, cx: &mut Context<Self>) {
        let Some(link) = self.server.read(cx).link().cloned() else {
            return notices::error("Can't change this", "The connection was closed.", cx);
        };
        cx.spawn(async move |this, cx| {
            match actions::change(&link.connection, &[sql], cx).await {
                Ok(Some(_)) => {}
                Ok(None) => return,
                Err(error) => {
                    cx.update(|cx| notices::error("Can't change this", error.to_string(), cx));
                }
            }
            let _ = this.update(cx, Self::refresh);
        })
        .detach();
    }

    fn row(
        &self,
        ix: usize,
        setting: &DatabaseSetting,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let this = cx.weak_entity();
        let (title, choices) = (setting.title, setting.choices.clone());
        h_flex()
            .items_start()
            .gap_4()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(theme.border.opacity(0.5))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(setting.about.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground.opacity(0.8))
                            .child(setting.name),
                    ),
            )
            .child(
                h_flex()
                    .w(px(220.))
                    .flex_shrink_0()
                    .justify_end()
                    .map(|this_row| match choices.is_empty() {
                        true => this_row.child(div().text_sm().child(setting.value.clone())),
                        false => this_row.child(
                            Button::new(("setting", ix))
                                .label(setting.value.clone())
                                .small()
                                .outline()
                                .dropdown_caret(true)
                                .accessibility_label(title)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for choice in &choices {
                                        let (this, choice) = (this.clone(), choice.clone());
                                        let label = format!("{}…", choice.label);
                                        menu = menu.item(PopupMenuItem::new(label).on_click(
                                            move |_, window, cx| {
                                                let choice = choice.clone();
                                                let _ = this.update(cx, |this, cx| {
                                                    this.ask(title, choice, window, cx);
                                                });
                                            },
                                        ));
                                    }
                                    menu
                                }),
                        ),
                    }),
            )
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let server = self.server.clone();
        self.poll.look(
            &server,
            None,
            |this: &mut Self| &mut this.poll,
            async |link| link.admin.settings(&link.session).await,
            |this, settings, _| this.settings = settings,
            cx,
        );
        let rows = self.settings.iter().enumerate();
        let rows: Vec<_> = rows
            .map(|(ix, setting)| self.row(ix, setting, cx))
            .collect();
        v_flex()
            .size_full()
            .children(
                self.poll
                    .error
                    .clone()
                    .map(|error| ui::banner(error, true, cx)),
            )
            .child(
                v_flex()
                    .id("settings")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(v_flex().w_full().max_w(px(900.)).children(rows)),
            )
    }
}
