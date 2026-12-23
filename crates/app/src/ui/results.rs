use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        table::{DataTable, TableState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{Query, QueryEvent, Session};

use super::{ResultGrid, count, grouped};

/// Runs SQL and shows what comes back, with a line about how it went.
pub struct Results {
    pub table: Entity<TableState<ResultGrid>>,
    query: Option<Rc<Query>>,
    /// Reads the events of the current query. Replacing it stops the old one.
    reader: Task<()>,
    status: SharedString,
    failed: bool,
}

impl Results {
    pub fn new(message: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|cx| {
            let mut grid = ResultGrid::default();
            grid.show_message(message.to_owned());
            TableState::new(grid, window, cx)
                .sortable(false)
                .cell_selectable(true)
        });
        Self {
            table,
            query: None,
            reader: Task::ready(()),
            status: "Ready".into(),
            failed: false,
        }
    }

    #[allow(dead_code, reason = "for views with a single result")]
    pub fn is_running(&self) -> bool {
        self.query.is_some()
    }

    pub fn set_status(&mut self, status: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = status.into();
        self.failed = false;
        cx.notify();
    }

    /// Says what went wrong. The whole message replaces an empty grid.
    pub fn fail(&mut self, message: &str, cx: &mut Context<Self>) {
        if self.table.read(cx).delegate().rows() == 0 {
            self.table.update(cx, |table, cx| {
                table.delegate_mut().show_message(message.to_owned());
                table.refresh(cx);
                cx.notify();
            });
        }
        let line = message.lines().next().unwrap_or_default().to_owned();
        self.set_status(line, cx);
        self.failed = true;
    }

    /// Drops the current query, which also cancels it on the server.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.reader = Task::ready(());
        self.query = None;
        self.table
            .update(cx, |table, _| table.delegate_mut().set_more(None));
        cx.notify();
    }

    /// Asks the server to stop. What has arrived stays.
    #[allow(dead_code, reason = "for views with a single result")]
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(query) = &self.query {
            query.cancel();
            self.set_status("Cancelling…", cx);
        }
    }

    /// Runs what the user wrote, in place of whatever ran before.
    #[allow(dead_code, reason = "for views with a single result")]
    pub fn run(&mut self, session: &Session, sql: &str, page: usize, cx: &mut Context<Self>) {
        self.stop(cx);
        let query = Rc::new(session.execute(sql, page));
        let events = query.events();
        self.query = Some(query);
        self.set_status("Running…", cx);
        self.table.update(cx, |table, cx| {
            table.delegate_mut().show_message("");
            table.clear_selection(cx);
            table.refresh(cx);
            cx.notify();
        });
        self.reader = cx.spawn(async move |this, cx| {
            while let Ok(first) = events.recv().await {
                // Everything that has arrived is applied before the next frame.
                let mut batch = vec![first];
                batch.extend(std::iter::from_fn(|| events.try_recv().ok()).take(32));
                let applied = this.update(cx, |this, cx| {
                    for event in batch {
                        this.apply(event, cx);
                    }
                });
                if applied.is_err() {
                    return;
                }
            }
        });
    }

    /// Shows one result of a query whose events somebody else reads and hands
    /// to [`Results::apply`].
    pub fn attach(&mut self, query: Rc<Query>, cx: &mut Context<Self>) {
        self.stop(cx);
        self.query = Some(query);
    }

    pub fn apply(&mut self, event: QueryEvent, cx: &mut Context<Self>) {
        let query = self.query.clone();
        let rows = self.table.update(cx, |table, cx| {
            cx.notify();
            match &event {
                QueryEvent::Columns(columns) => {
                    table.delegate_mut().start(columns);
                    table.refresh(cx);
                    table.scroll_to_row(0, cx);
                }
                QueryEvent::Paused => table.delegate_mut().set_more(query),
                QueryEvent::Failed(_) => table.delegate_mut().set_more(None),
                _ => {}
            }
            table.delegate().rows()
        });
        match event {
            QueryEvent::Rows(batch) => {
                let rows = rows + batch.rows();
                self.table
                    .update(cx, |table, _| table.delegate_mut().push(batch));
                self.set_status(format!("{} so far", count(rows, "row", "rows")), cx);
            }
            QueryEvent::Paused => {
                let rows = grouped(rows);
                self.set_status(format!("First {rows} rows. Scroll down for more."), cx);
            }
            QueryEvent::StatementDone(done) => {
                let status = match done.cut_off {
                    // Counting them all isn't always possible.
                    Some(cut) if cut == done.rows => {
                        format!("First {}", count(rows, "row", "rows"))
                    }
                    Some(_) => format!(
                        "First {} of {}",
                        grouped(rows),
                        count(done.rows as usize, "row", "rows")
                    ),
                    None => count(done.rows as usize, "row", "rows"),
                };
                self.set_status(status, cx);
            }
            QueryEvent::Finished { elapsed } => {
                let ms = elapsed.as_secs_f64() * 1000.;
                self.set_status(format!("{} · {ms:.0} ms", self.status), cx);
                self.query = None;
            }
            QueryEvent::Failed(error) => {
                self.query = None;
                self.fail(&error.message, cx);
            }
            QueryEvent::Columns(_) | QueryEvent::Notice(_) => {}
        }
    }
}

impl Render for Results {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(DataTable::new(&self.table).bordered(false).small()),
            )
            .child(
                div()
                    .id("result-status")
                    .flex_shrink_0()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .truncate()
                    .text_color(match self.failed {
                        true => cx.theme().danger,
                        false => cx.theme().muted_foreground,
                    })
                    .child(self.status.clone()),
            )
    }
}
