//! How the server runs a statement, as a drawing, a table, and text, with tips
//! to make it faster. The plan itself comes from the editor, which has the
//! session, or from the statistics about statements.

mod diagram;
mod steps;
mod view;

use gpui_kit::{App, AppContext as _, AsyncApp, Window};
use otterbase_core::{
    QueryError, RowBatch, Session,
    admin::{ExplainOptions, Plan, Tip},
    dialect::redact,
};
use serde_json::json;
use uuid::Uuid;

pub use self::view::PlanView;
use crate::{
    registry::{Registry, Saved},
    shell,
    state::{State, notices},
};

/// Longer plans aren't kept for the next start.
const KEPT: usize = 4 * 1024 * 1024;

pub fn register(registry: &mut Registry) {
    registry.document::<PlanView>();
}

/// A plan with everything that is shown about it.
#[derive(Clone)]
pub struct Explained {
    connection: Uuid,
    driver: &'static str,
    /// Without passwords.
    statement: String,
    pub plan: Plan,
    pub tips: Vec<Tip>,
}

impl Explained {
    /// Reads what the server sent, and looks for tips.
    pub async fn read(
        connection: Uuid,
        session: &Session,
        statement: String,
        text: String,
        cx: &mut AsyncApp,
    ) -> Result<Self, QueryError> {
        let driver = session.driver();
        let Some(admin) = driver.administration() else {
            return Err(QueryError::new("This kind of database has no plans."));
        };
        let read = async move { admin.read_plan(&text) };
        let plan = cx.background_executor().spawn(read).await?;
        // The plan is worth showing without them.
        let facts = admin.plan_facts(session, &statement, &plan).await;
        let tips = facts.map_or_else(|_| Vec::new(), |facts| admin.plan_tips(&plan, &facts));
        let rules = driver.dialect().lex_rules();
        Ok(Self {
            connection,
            driver: driver.id(),
            statement: redact(&statement, rules).into_owned(),
            plan,
            tips,
        })
    }

    fn save(&self) -> Saved {
        let is_kept = self.plan.raw.len() <= KEPT;
        Saved {
            connection: Some(self.connection),
            state: json!({
                "driver": self.driver,
                "statement": self.statement,
                "tips": self.tips,
            }),
            text: match is_kept {
                true => self.plan.raw.clone(),
                false => String::new(),
            },
        }
    }

    fn restore(saved: &Saved) -> Option<Self> {
        let driver = saved.state.get("driver")?.as_str()?;
        let driver = otterbase_core::driver::by_id(driver)?;
        let tips = saved.state.get("tips").cloned().unwrap_or_default();
        Some(Self {
            connection: saved.connection.unwrap_or_default(),
            driver: driver.id(),
            statement: saved.state.get("statement")?.as_str()?.to_owned(),
            plan: driver.administration()?.read_plan(&saved.text).ok()?,
            tips: serde_json::from_value(tips).unwrap_or_default(),
        })
    }
}

/// A row of what the server says about a statement, which is mostly a single
/// text.
pub fn line(batch: &RowBatch, row: usize) -> String {
    let cells = (0..batch.columns()).map(|column| batch.cell(row, column).unwrap_or_default());
    cells.collect::<Vec<_>>().join("\t")
}

/// Shows a plan in a tab of its own, so that it can be compared with the one
/// after a change.
pub fn open(explained: Explained, window: &mut Window, cx: &mut App) {
    shell::open::<PlanView>(explained.save(), window, cx);
}

/// Explains a statement from the statistics, which can have `$1` in place of
/// its values, without running it.
pub fn open_generic(
    connection: Uuid,
    database: String,
    sql: String,
    window: &mut Window,
    cx: &mut App,
) {
    let connections = State::global(cx).connections.clone();
    let opened = connections.update(cx, |connections, cx| connections.open(connection, cx));
    let window = window.window_handle();
    cx.spawn(async move |cx| {
        let explained = async {
            let stopped = || QueryError::new("Connecting was stopped.");
            let failed = |error: otterbase_core::ConnectError| QueryError::new(error.message);
            let open = opened.recv().await.map_err(|_| stopped())?;
            let session = open.map_err(failed)?.open_session().recv().await;
            let session = session.map_err(|_| stopped())?.map_err(failed)?;
            let Some(admin) = session.driver().administration() else {
                return Err(QueryError::new("This kind of database has no plans."));
            };
            let enter = admin.enter_database(&database);
            if let Some(enter) = enter.filter(|_| !database.is_empty()) {
                session.fetch(&enter).await?;
            }
            let options = ExplainOptions {
                analyze: false,
                generic: sql.contains('$') && admin.terms(session.server()).explains_without_values,
            };
            let explain = admin.explain(session.server(), &sql, options)?;
            // This session isn't used for anything else.
            if let Some([before, _]) = admin.explain_settings(session.server(), &explain) {
                session.fetch(before).await?;
            }
            let rows = session.fetch(&explain).await?;
            let batches = rows.into_batches();
            let lines = batches
                .iter()
                .flat_map(|batch| (0..batch.rows()).map(|row| line(batch, row)));
            let lines: Vec<_> = lines.collect();
            Explained::read(connection, &session, sql, lines.join("\n"), cx).await
        };
        let explained: Result<Explained, QueryError> = explained.await;
        let _ = cx.update_window(window, |_, window, cx| match explained {
            Ok(explained) => open(explained, window, cx),
            Err(error) => notices::error("Can't explain this", error.to_string(), cx),
        });
    })
    .detach();
}
