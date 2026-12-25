//! How a database is set up, in plain words, and changing it.

use gpui_kit::{
    component::{
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{DatabaseSetting, SettingChoice};

use super::{actions, poll::Poll, server::Server};
use crate::{
    state::notices,
    ui::{self, ActiveLook as _, Letters as _, NoteKind, size},
};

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
        ui::open_dialog(window, cx, move |dialog, window, cx| {
            let (this, changed) = (this.clone(), choice.clone());
            dialog
                .title(format!("{title}: {}", choice.label))
                .w(size(480.).to_pixels(window.rem_size()))
                .child(
                    v_flex()
                        .gap(size(12.))
                        .children(
                            choice
                                .note
                                .map(|note| ui::note(NoteKind::Warning, note, cx)),
                        )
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
        let look = *cx.look();
        let mono = ui::CODE_FONT;
        let this = cx.weak_entity();
        let (title, choices) = (setting.title, setting.choices.clone());
        h_flex()
            .gap(size(20.))
            .py(size(12.))
            .when(ix > 0, |this| this.border_t_1().border_color(look.row_line))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(size(2.))
                    .body()
                    .child(div().font_weight(FontWeight::BOLD).child(title))
                    .child(
                        div()
                            .small_text()
                            .text_color(look.quiet)
                            .child(setting.about.clone()),
                    )
                    .child(
                        div()
                            .small_text()
                            .font_family(mono)
                            .text_color(look.quiet)
                            .child(setting.name),
                    ),
            )
            .child(
                h_flex()
                    .w(size(220.))
                    .flex_shrink_0()
                    .justify_end()
                    .map(|this_row| match choices.is_empty() {
                        true => this_row.child(div().body().child(setting.value.clone())),
                        false => this_row.child(
                            ui::select_button(("setting", ix), setting.value.clone(), cx)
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
                    .px(size(16.))
                    .pb(size(16.))
                    .child(
                        ui::card(cx)
                            .w_full()
                            .max_w(size(900.))
                            .py(size(6.))
                            .gap_0()
                            .children(rows),
                    ),
            )
    }
}
