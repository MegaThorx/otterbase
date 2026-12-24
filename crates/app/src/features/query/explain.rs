//! Asks for the plan of the statement at the cursor.

use async_channel::bounded;
use gpui_kit::{
    component::{
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogAction, DialogClose, DialogFooter},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Origin, QueryError, QueryEvent, Request, Session, TransactionState,
    admin::{ExplainOptions, Measuring},
    dialect::{Risk, redact},
};

use super::{QueryEditor, What};
use crate::{
    features::explain::{self, Explained},
    guard,
    state::{State, notices},
    ui,
};

/// A statement that is sent whatever happens to the tab, at the latest when
/// this is dropped. It undoes what a measured statement did.
struct Always {
    session: Session,
    sql: Option<&'static str>,
}

impl Always {
    fn new(session: &Session, sql: &'static str) -> Self {
        Self {
            session: session.clone(),
            sql: Some(sql),
        }
    }

    /// Sends it even if nobody waits for the answer.
    fn send(&mut self) -> Option<otterbase_core::Query> {
        let query = self.session.run(Request {
            sql: self.sql.take()?.to_owned(),
            origin: Origin::App,
            page: usize::MAX,
            begin: None,
        });
        query.finish();
        Some(query)
    }

    async fn now(mut self) -> Result<(), QueryError> {
        let Some(query) = self.send() else {
            return Ok(());
        };
        let events = query.events();
        while let Ok(event) = events.recv().await {
            if let QueryEvent::Failed(error) = event {
                return Err(error);
            }
        }
        Ok(())
    }
}

impl Drop for Always {
    fn drop(&mut self) {
        self.send();
    }
}

/// What becomes of the changes that a measured statement makes.
#[derive(Clone, Copy, PartialEq)]
enum Changes {
    RollBack,
    Keep,
}

impl QueryEditor {
    pub(super) fn can_explain(&self, cx: &App) -> bool {
        let connections = State::global(cx).connections.read(cx);
        self.connection
            .is_none_or(|id| connections.can_administrate(id, |can| can.explain))
    }

    pub(super) fn can_measure(&self, cx: &App) -> bool {
        let connections = State::global(cx).connections.read(cx);
        self.connection
            .is_none_or(|id| connections.can_administrate(id, |can| can.measured_plans))
    }

    /// Shows how the server would run the statement at the cursor, or runs it
    /// and measures. What it changes is undone, unless the user wants it.
    pub fn explain(&mut self, analyze: bool, cx: &mut Context<Self>) {
        if self.is_busy(cx) {
            let text = "Wait for it, cancel it, or use another tab.";
            return notices::info("A query is still running", text, cx);
        }
        self.clear_error(cx);
        let find = self.find_part(What::Statement, cx);
        let this = cx.weak_entity();
        self.preparing = Some(cx.spawn(async move |_, cx| {
            let _ = Self::explain_steps(&this, find, analyze, cx).await;
            let _ = this.update(cx, |this, cx| {
                this.preparing = None;
                this.update_transaction(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    async fn explain_steps(
        this: &WeakEntity<Self>,
        find: Task<Option<(String, Option<usize>)>>,
        analyze: bool,
        cx: &mut AsyncApp,
    ) -> Option<()> {
        let fail = |message: &str, cx: &mut AsyncApp| {
            let _ = this.update(cx, |this, cx| this.fail(message, cx));
        };
        let prepared = Self::read_part(this, find, cx).await?;
        if prepared.statements.len() > 1 {
            fail("Select a single statement to explain.", cx);
            return None;
        }
        let statement = prepared.filled.sql;
        let session = Self::session(this, cx).await?;
        let connection = this.read_with(cx, |this, _| this.connection).ok()??;
        let Some(admin) = session.driver().administration() else {
            fail("This kind of database has no plans to show.", cx);
            return None;
        };
        let options = ExplainOptions {
            analyze,
            generic: false,
        };
        let sql = match admin.explain(session.server(), &statement, options) {
            Ok(sql) => sql,
            Err(error) => {
                fail(&error.message, cx);
                return None;
            }
        };

        let dialect = session.driver().dialect();
        let mut changes = Changes::RollBack;
        if analyze && dialect.risk(&sql) != Risk::Reads {
            let window = this.read_with(cx, |this, _| this.window).ok()?;
            let shown = redact(&statement, dialect.lex_rules()).into_owned();
            let measuring = match admin.measuring(&session, &statement).await {
                Ok(measuring) => measuring,
                Err(error) => {
                    fail(&error.to_string(), cx);
                    return None;
                }
            };
            let answer = window.update(cx, |_, window, cx| ask(shown, measuring, window, cx));
            changes = answer.ok()?.recv().await.ok()?;
        }
        let allowed = cx.update(|cx| guard::allows(connection, &sql, cx));
        if !allowed.await {
            return None;
        }
        // The user had time to pick another connection.
        let is_same = this.read_with(cx, |this, _| this.connection == Some(connection));
        if !is_same.ok()? {
            return None;
        }
        Self::settle(this, cx).await?;

        let form = admin.explain_settings(session.server(), &sql);
        let begin = this.read_with(cx, |this, cx| this.begin(cx)).ok()?;
        let explained = async {
            // The user's own statements get their form back afterwards.
            let form = match form {
                Some([before, after]) => {
                    let after = Always::new(&session, after);
                    Always::new(&session, before).now().await?;
                    Some(after)
                }
                None => None,
            };
            let explained = match (analyze, changes) {
                (true, Changes::RollBack) => measure(&session, sql).await,
                _ => read(&session, sql, begin.filter(|_| analyze)).await,
            };
            if let Some(form) = form {
                form.now().await?;
            }
            explained
        };
        let explained: Result<String, QueryError> = explained.await;
        let text = match explained {
            Ok(text) => text,
            Err(error) => {
                fail(&error.to_string(), cx);
                return None;
            }
        };
        let explained = Explained::read(connection, &session, statement, text, cx).await;
        let explained = match explained {
            Ok(explained) => explained,
            Err(error) => {
                fail(&error.to_string(), cx);
                return None;
            }
        };
        let window = this.read_with(cx, |this, _| this.window).ok()?;
        let _ = window.update(cx, |_, window, cx| explain::open(explained, window, cx));
        Some(())
    }
}

/// Runs it in a transaction that is rolled back, or up to a savepoint if the
/// user has one open.
async fn measure(session: &Session, sql: String) -> Result<String, QueryError> {
    let (start, undo) = match session.transaction() {
        TransactionState::None => ("begin", "rollback"),
        TransactionState::Open => (
            "savepoint otterbase_explain",
            "rollback to savepoint otterbase_explain; release savepoint otterbase_explain",
        ),
        TransactionState::Failed => {
            return Err(QueryError::new(
                "The transaction of this tab has failed. Roll it back first.",
            ));
        }
    };
    // Before it starts: it could be stopped while the answer is on its way.
    let undo = Always::new(session, undo);
    Always::new(session, start).now().await?;
    let result = read(session, sql, None).await;
    let undone = undo.now().await;
    let text = result?;
    undone.map(|()| text)
}

/// The plan, which the server sends in one row or in one for each line.
async fn read(session: &Session, sql: String, begin: Option<String>) -> Result<String, QueryError> {
    let query = session.run(Request {
        sql,
        origin: Origin::User,
        page: usize::MAX,
        begin,
    });
    let events = query.events();
    let mut lines = Vec::new();
    while let Ok(event) = events.recv().await {
        match event {
            QueryEvent::Rows(batch) => {
                lines.extend((0..batch.rows()).map(|row| explain::line(&batch, row)));
            }
            QueryEvent::Failed(error) => return Err(error),
            _ => {}
        }
    }
    Ok(lines.join("\n"))
}

/// What to do about changes. Closed without an answer if the user cancels.
fn ask(
    statement: String,
    measuring: Measuring,
    window: &mut Window,
    cx: &mut App,
) -> async_channel::Receiver<Changes> {
    let (answer, answered) = bounded(1);
    window.open_dialog(cx, move |dialog, _, cx| {
        let (kept, undone) = (answer.clone(), answer.clone());
        let Measuring {
            about,
            can_roll_back,
            changes_rows,
        } = measuring.clone();
        dialog
            .title("This statement changes data")
            .w(px(600.))
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_3()
                    .text_sm()
                    .child(ui::code_block(statement.clone().into(), cx))
                    .child(about),
            )
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                    .when(changes_rows, |this| {
                        this.child(
                            Button::new("keep")
                                .label("Run and keep the changes")
                                .outline()
                                .danger()
                                .on_click(move |_, window, cx| {
                                    let _ = kept.try_send(Changes::Keep);
                                    window.close_dialog(cx);
                                }),
                        )
                    })
                    .when(can_roll_back, |this| {
                        let label = match changes_rows {
                            true => "Run and roll back",
                            false => "Measure",
                        };
                        this.child(
                            DialogAction::new()
                                .child(Button::new("roll-back").label(label).primary()),
                        )
                    }),
            )
            .on_ok(move |_, _, _| {
                if can_roll_back {
                    let _ = undone.try_send(Changes::RollBack);
                }
                can_roll_back
            })
    });
    ui::hold_focus(window, cx);
    answered
}
