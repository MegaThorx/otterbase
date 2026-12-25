//! The bar above the text: running and transactions. The connection is in
//! the title bar.

use std::time::{Duration, Instant};

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use otterbase_core::{TransactionState, dialect::Isolation};

use super::{QueryEditor, What};
use crate::{
    features::{schedule, snippets},
    registry::commands,
    ui::{self, ActiveLook as _, Letters as _, menus::Entry, size},
};

/// A run has to last this long before the bar changes for it.
const SHOWN_AFTER: Duration = Duration::from_millis(200);
const TICK: Duration = Duration::from_secs(1);

/// There while a statement runs.
pub(super) struct Clock {
    since: Instant,
    _tick: Task<()>,
}

impl QueryEditor {
    pub(super) fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let running = self.running_time(cx);
        ui::bar()
            .flex_wrap()
            // One that waits for somebody to scroll down can be run again.
            .child(match self.is_busy(cx) {
                true => ui::danger_button("cancel", "Stop")
                    .icon(IconName::Square)
                    .tooltip(commands::with_shortcut(
                        "Stop the running query",
                        "query.cancel",
                        cx,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                false => ui::primary_button("run", "Run")
                    .icon(IconName::Play)
                    .tooltip(commands::with_shortcut(
                        match super::RUN.get(cx) {
                            What::Statement => "Run the selection or the statement at the cursor",
                            _ => "Run the selection or everything",
                        },
                        "query.run",
                        cx,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
            })
            .map(|bar| match running {
                // Everything else waits, too.
                Some(time) => bar.child(
                    div()
                        .id("running-time")
                        .px(size(4.))
                        .body()
                        .text_color(cx.look().quiet)
                        .child(time),
                ),
                None => self.tools(bar, cx),
            })
    }

    /// What works while nothing runs.
    fn tools(&self, bar: Div, cx: &mut Context<Self>) -> Div {
        bar.children(self.transaction_buttons(cx))
            .when(
                self.can_explain(cx) && self.transaction == TransactionState::None,
                |bar| {
                    bar.child(
                        ui::ghost_button("explain", "Explain")
                            .icon(IconName::Workflow)
                            .tooltip(commands::with_shortcut(
                                "Show how the database runs this statement",
                                "query.explain",
                                cx,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.explain(false, cx))),
                    )
                },
            )
            .child(self.more(cx))
            .child(ui::gap())
            .child(self.commit_picker(cx))
    }

    /// How long the server has been at it. Not at once, as the bar would only
    /// flicker with all that is over in no time.
    pub(super) fn running_time(&self, cx: &App) -> Option<SharedString> {
        let clock = self.clock.as_ref()?;
        let passed = cx.background_executor().now().duration_since(clock.since);
        (passed >= SHOWN_AFTER).then(|| match passed.as_secs() {
            0 => "running".into(),
            seconds @ ..60 => format!("running for {seconds} s").into(),
            _ => format!("running for {}", ui::duration(passed)).into(),
        })
    }

    /// Starts or stops the clock. It ticks once a second while a statement
    /// runs, and not at all otherwise.
    pub(super) fn follow_time(&mut self, cx: &mut Context<Self>) {
        if !self.outcome.read(cx).is_busy() {
            self.clock = None;
        } else if self.clock.is_none() {
            let tick = cx.spawn(async move |this, cx| {
                let mut wait = SHOWN_AFTER;
                loop {
                    cx.background_executor().timer(wait).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                    wait = match wait {
                        SHOWN_AFTER => TICK - SHOWN_AFTER,
                        _ => TICK,
                    };
                }
            });
            self.clock = Some(Clock {
                since: cx.background_executor().now(),
                _tick: tick,
            });
        }
    }

    /// Everything that doesn't get a button.
    fn more(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        ui::menus::more_button("query-more", move |_, cx| more(&this, cx), cx)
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

    /// Only there while a transaction is open.
    fn transaction_buttons(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let look = cx.look();
        let (color, text) = match self.transaction {
            TransactionState::None => return None,
            TransactionState::Open => (look.warning, "Transaction open"),
            TransactionState::Failed => (look.danger, "Transaction failed"),
        };
        let row = h_flex()
            .gap(size(6.))
            .when(self.transaction == TransactionState::Open, |row| {
                row.child(
                    ui::plain_button("commit", "Commit")
                        .disabled(!self.can_commit(cx))
                        .tooltip("Keep the changes of the transaction")
                        .on_click(cx.listener(|this, _, _, cx| this.commit(cx))),
                )
            })
            .child(
                ui::ghost_button("rollback", "Roll back")
                    .disabled(!self.can_roll_back(cx))
                    .tooltip("Undo the changes of the transaction")
                    .on_click(cx.listener(|this, _, _, cx| this.roll_back(cx))),
            )
            .child(
                h_flex()
                    .id("transaction")
                    .px(size(6.))
                    .gap(size(6.))
                    .body()
                    .text_color(color)
                    .child(div().size(size(7.)).rounded_full().bg(color))
                    .child(text),
            );
        Some(row)
    }

    fn commit_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (manual, isolation) = (self.manual_commit, self.isolation);
        let has_isolation = self.dialect(cx).has_isolation();
        let this = cx.weak_entity();
        ui::select_button(
            "commit-mode",
            if manual {
                "Commit by hand"
            } else {
                "Auto-commit"
            },
            cx,
        )
        .min_w(size(140.))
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

    /// Changes the connection, after asking if that ends a transaction.
    pub fn choose_connection(
        &mut self,
        id: uuid::Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

/// It belongs to this tab, whichever is the active one.
pub(super) fn more(this: &WeakEntity<QueryEditor>, cx: &App) -> Vec<Entry> {
    type Act = fn(&mut QueryEditor, &mut Window, &mut Context<QueryEditor>);
    let entry = |title: &'static str, group, id: &'static str, act: Act| {
        let this = this.clone();
        let entry = Entry::new(title, group, move |window, cx| {
            let _ = this.update(cx, |this, cx| act(this, window, cx));
        });
        entry.keys_of(id)
    };
    let Some(editor) = this.upgrade() else {
        return Vec::new();
    };
    let editor = editor.read(cx);
    // What Run doesn't do by itself.
    let mut entries = match super::RUN.get(cx) {
        What::Statement => vec![entry(
            "Run everything",
            "run",
            "query.run_all",
            |this, _, cx| this.run_part(What::All, cx),
        )],
        _ => vec![Entry::new("Run the statement at the cursor", "run", {
            let this = this.clone();
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.run_part(What::Statement, cx));
            }
        })],
    };
    if editor.is_running(cx) && !editor.is_busy(cx) {
        let stop = entry("Stop reading rows", "run", "query.cancel", |this, _, cx| {
            this.cancel(cx);
        });
        entries.push(stop);
    }
    if editor.can_measure(cx) {
        entries.push(entry(
            "Run and measure",
            "run",
            "query.explain_analyze",
            |this, _, cx| this.explain(true, cx),
        ));
    }
    entries.push(entry(
        "Format SQL",
        "text",
        "query.format",
        QueryEditor::format,
    ));
    entries.push(entry(
        "Save query…",
        "text",
        "snippets.save",
        |this, window, cx| {
            snippets::save_new(this.selection_or_all(cx), window, cx);
        },
    ));
    if editor.connection.is_some() && !editor.selection_or_all(cx).trim().is_empty() {
        entries.push(Entry::new("Run on a schedule…", "text", {
            let this = this.clone();
            move |_, cx| {
                if let Some(this) = this.upgrade() {
                    schedule::add_sql(&this, cx);
                }
            }
        }));
    }
    entries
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
