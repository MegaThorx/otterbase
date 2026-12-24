//! The buttons above the text: running, transactions, and the connection.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use otterbase_core::{TransactionState, dialect::Isolation};

use super::{QueryEditor, What};
use crate::{registry::commands, state::State, ui};

impl QueryEditor {
    pub(super) fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let running = self.is_running(cx);
        let this = cx.weak_entity();
        h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("run")
                    .label("Run")
                    .icon(IconName::Play)
                    .primary()
                    .small()
                    .tooltip(commands::with_shortcut(
                        match super::RUN.get(cx) {
                            What::Statement => "Run the selection or the statement at the cursor",
                            _ => "Run the selection or everything",
                        },
                        "query.run",
                        cx,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
            )
            .child(
                Button::new("run-more")
                    .icon(IconName::ChevronDown)
                    .ghost()
                    .small()
                    .tooltip("Other ways to run")
                    .dropdown_menu(move |menu, _, _| {
                        let item = |label: &'static str, what: What| {
                            let this = this.clone();
                            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                let _ = this.update(cx, |this, cx| this.run_part(what, cx));
                            })
                        };
                        menu.item(item("Run statement at cursor", What::Statement))
                            .item(item("Run everything", What::All))
                    }),
            )
            .child(
                Button::new("cancel")
                    .label("Cancel")
                    .small()
                    .disabled(!running)
                    .tooltip(commands::with_shortcut(
                        "Stop the running query",
                        "query.cancel",
                        cx,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )
            .when(self.can_explain(cx), |bar| {
                bar.child(
                    Button::new("explain")
                        .icon(IconName::Workflow)
                        .ghost()
                        .small()
                        .tooltip("Show how the database runs this statement")
                        .dropdown_menu({
                            let this = cx.weak_entity();
                            let measures = self.can_measure(cx);
                            move |menu, _, _| {
                                let item = |label: &'static str, analyze: bool| {
                                    let this = this.clone();
                                    PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                        let _ =
                                            this.update(cx, |this, cx| this.explain(analyze, cx));
                                    })
                                };
                                menu.item(item("Explain", false))
                                    .when(measures, |menu| menu.item(item("Run and measure", true)))
                            }
                        }),
                )
            })
            .child(
                Button::new("format")
                    .icon(IconName::TextAlignStart)
                    .ghost()
                    .small()
                    .tooltip(commands::with_shortcut(
                        "Format the selection or everything",
                        "query.format",
                        cx,
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.format(window, cx))),
            )
            .child(
                h_flex()
                    .ml_auto()
                    .gap_1()
                    .children(self.transaction_buttons(cx))
                    .child(self.commit_picker(cx))
                    .child(self.connection_picker(cx)),
            )
    }

    fn can_end(&self, cx: &App) -> bool {
        self.transaction != TransactionState::None && !self.is_busy(cx)
    }

    pub(super) fn can_commit(&self, cx: &App) -> bool {
        self.can_end(cx) && self.transaction == TransactionState::Open
    }

    pub(super) fn can_roll_back(&self, cx: &App) -> bool {
        self.can_end(cx)
    }

    /// Reads what the server said last.
    pub(super) fn update_transaction(&mut self, cx: &mut Context<Self>) {
        let now = match &self.session {
            Some(session) if !session.is_closed() => session.transaction(),
            _ => TransactionState::None,
        };
        if now != self.transaction {
            self.transaction = now;
            cx.notify();
        }
        if now == TransactionState::None && !self.outcome.read(cx).is_busy() {
            self.session_rests(cx);
        }
    }

    pub(super) fn commit(&mut self, cx: &mut Context<Self>) {
        if self.can_commit(cx) {
            self.end_transaction("commit", "Committed.", cx);
        }
    }

    pub(super) fn roll_back(&mut self, cx: &mut Context<Self>) {
        if self.can_roll_back(cx) {
            self.end_transaction("rollback", "Rolled back.", cx);
        }
    }

    fn end_transaction(&mut self, sql: &'static str, done: &'static str, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        // A result that waits for more rows would hold it up.
        self.outcome.update(cx, |outcome, cx| outcome.release(cx));
        self.ending = Some(cx.spawn(async move |this, cx| {
            let result = session.fetch(sql).await;
            let _ = this.update(cx, |this, cx| {
                this.ending = None;
                this.update_transaction(cx);
                match result {
                    Ok(_) => this
                        .outcome
                        .update(cx, |outcome, cx| outcome.tell(done, cx)),
                    Err(error) => this.fail(&error.message, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_commit(&mut self, manual: bool, isolation: Isolation, cx: &mut Context<Self>) {
        self.manual_commit = manual;
        self.isolation = isolation;
        self.outcome.read(cx).set_begin(self.begin(cx));
        cx.emit(crate::registry::DocumentEvent::Changed);
        cx.notify();
    }

    /// Only there while a transaction is open, or could be.
    fn transaction_buttons(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let theme = cx.theme();
        let (color, text) = match self.transaction {
            TransactionState::None if self.manual_commit => {
                (theme.muted_foreground, "No transaction")
            }
            TransactionState::None => return None,
            TransactionState::Open => (theme.warning, "Transaction open"),
            TransactionState::Failed => (theme.danger, "Transaction failed"),
        };
        let row = h_flex()
            .gap_1()
            .child(
                h_flex()
                    .id("transaction")
                    .px_1()
                    .gap_1p5()
                    .text_sm()
                    .text_color(color)
                    .child(div().size_1p5().rounded_full().bg(color))
                    .child(text),
            )
            .child(
                Button::new("commit")
                    .label("Commit")
                    .small()
                    .disabled(!self.can_commit(cx))
                    .tooltip("Keep the changes of the transaction")
                    .on_click(cx.listener(|this, _, _, cx| this.commit(cx))),
            )
            .child(
                Button::new("rollback")
                    .label("Roll back")
                    .small()
                    .disabled(!self.can_roll_back(cx))
                    .tooltip("Undo the changes of the transaction")
                    .on_click(cx.listener(|this, _, _, cx| this.roll_back(cx))),
            );
        Some(row)
    }

    fn commit_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (manual, isolation) = (self.manual_commit, self.isolation);
        let has_isolation = self.dialect(cx).has_isolation();
        let this = cx.weak_entity();
        Button::new("commit-mode")
            .label(if manual {
                "Manual commit"
            } else {
                "Auto-commit"
            })
            .small()
            .ghost()
            .dropdown_caret(true)
            .tooltip("Whether each statement is committed right away")
            .dropdown_menu(move |mut menu, _, _| {
                let item = |label: &'static str, checked: bool, manual: bool, level: Isolation| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.set_commit(manual, level, cx));
                        })
                };
                menu = menu
                    .item(item("Commit each statement", !manual, false, isolation))
                    .item(item("Commit by hand", manual, true, isolation));
                if !has_isolation {
                    return menu;
                }
                menu = menu.separator().label("Isolation of manual transactions");
                for level in Isolation::ALL {
                    let label = match level {
                        Isolation::Default => "Server default",
                        Isolation::ReadCommitted => "Read committed",
                        Isolation::RepeatableRead => "Repeatable read",
                        Isolation::Serializable => "Serializable",
                    };
                    menu = menu.item(item(label, level == isolation, manual, level));
                }
                menu
            })
    }

    fn connection_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connections = State::global(cx).connections.read(cx);
        let profile = self.connection.and_then(|id| connections.profile(id));
        let name = profile.map_or("No connection", |profile| &profile.name);
        let this = cx.weak_entity();
        h_flex()
            .gap_2()
            .children(
                profile
                    .and_then(|profile| profile.color)
                    .map(|color| ui::color_dot(color, cx)),
            )
            .child(
                Button::new("connection")
                    .label(name.to_owned())
                    .small()
                    .ghost()
                    .dropdown_caret(true)
                    .tooltip("The connection this tab uses")
                    .dropdown_menu(move |mut menu, _, cx| {
                        let current = this.read_with(cx, |this, _| this.connection).ok().flatten();
                        let connections = State::global(cx).connections.read(cx);
                        for profile in connections.profiles() {
                            let (id, this) = (profile.id, this.clone());
                            menu = menu.item(
                                PopupMenuItem::new(profile.name.clone())
                                    .checked(current == Some(id))
                                    .on_click(move |_, window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.choose_connection(id, window, cx);
                                        });
                                    }),
                            );
                        }
                        menu.separator().item(
                            PopupMenuItem::new("Add connection…").on_click(|_, window, cx| {
                                commands::run("connection.add", window, cx)
                            }),
                        )
                    }),
            )
    }

    /// Changes the connection, after asking if that ends a transaction.
    fn choose_connection(&mut self, id: uuid::Uuid, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::{WindowExt as _, button::ButtonVariant};
        let is_open = self.transaction != TransactionState::None;
        let has_changes = self.outcome.read(cx).is_unsaved(cx);
        if !(is_open || has_changes) || self.connection == Some(id) {
            return self.set_connection(id, cx);
        }
        let mut lost = Vec::new();
        if is_open {
            lost.push("The open transaction of this tab is rolled back.");
        }
        if has_changes {
            lost.push("Changed rows in its results can't be saved any more.");
        }
        let lost = lost.join(" ");
        let answer = match is_open {
            true => "Roll back and change",
            false => "Change",
        };
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Change the connection?")
                .description(lost.clone())
                .ok_text(answer)
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.set_connection(id, cx));
                    true
                })
        });
    }
}

/// What the toolbar does, for tests of other modules.
#[cfg(test)]
impl QueryEditor {
    pub fn open_transaction(&self) -> TransactionState {
        self.transaction
    }

    pub fn commit_by_hand(&mut self, by_hand: bool, cx: &mut Context<Self>) {
        self.set_commit(by_hand, self.isolation, cx);
    }

    pub fn change_connection(&mut self, id: uuid::Uuid, cx: &mut Context<Self>) {
        self.set_connection(id, cx);
    }
}
