use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, Input, InputEvent, InputState},
        resizable::{resizable_panel, v_resizable},
        table::{DataTable, TableState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{Core, Query, QueryEvent, Session};

use crate::grid::ResultGrid;

gpui_kit::actions!(otterbase, [RunQuery, CancelQuery]);

/// Rows fetched at first and each time the end of the grid comes near.
const PAGE: usize = 10_000;

enum Connection {
    None,
    Connecting,
    Open(Session),
}

pub struct Workspace {
    core: Core,
    connection: Connection,
    query: Option<Rc<Query>>,
    /// Reads the events of the current query. Replacing it stops the old one.
    reader: Task<()>,
    url: Entity<InputState>,
    pub editor: Entity<EditorState>,
    pub table: Entity<TableState<ResultGrid>>,
    status: SharedString,
    failed: bool,
    pub page: usize,
}

impl Workspace {
    pub fn new(core: Core, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = std::env::var("OTTERBASE_URL").unwrap_or_default();
        let url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("postgres://user@localhost:5432/database")
                .default_value(initial.clone())
        });
        cx.subscribe(&url, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.connect(cx);
            }
        })
        .detach();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .default_value("select * from pg_catalog.pg_class;\n")
        });
        let table = cx.new(|cx| {
            let mut grid = ResultGrid::default();
            grid.show_message("Connect, then press Ctrl+Enter to run the query.");
            TableState::new(grid, window, cx)
                .sortable(false)
                .cell_selectable(true)
        });
        let mut this = Self {
            core,
            connection: Connection::None,
            query: None,
            reader: Task::ready(()),
            url,
            editor,
            table,
            status: "Not connected".into(),
            failed: false,
            page: PAGE,
        };
        if initial.is_empty() {
            this.url.update(cx, |url, cx| url.focus(window, cx));
        } else {
            this.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
            this.connect(cx);
        }
        this
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.connection, Connection::Open(_))
    }

    pub fn is_running(&self) -> bool {
        self.query.is_some()
    }

    fn set_status(&mut self, status: impl Into<SharedString>, failed: bool) {
        self.status = status.into();
        self.failed = failed;
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.connection, Connection::None) {
            return;
        }
        let result = self.core.connect(&self.url.read(cx).value());
        self.connection = Connection::Connecting;
        self.set_status("Connecting…", false);
        cx.spawn(async move |this, cx| {
            let Ok(result) = result.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(session) => {
                        this.set_status("Connected", false);
                        this.connection = Connection::Open(session);
                    }
                    Err(error) => {
                        this.set_status(error.to_string(), true);
                        this.connection = Connection::None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        self.connection = Connection::None;
        self.set_status("Not connected", false);
        cx.notify();
    }

    /// Drops the current query, which also cancels it on the server.
    fn stop(&mut self, cx: &mut Context<Self>) {
        self.reader = Task::ready(());
        self.query = None;
        self.table
            .update(cx, |table, _| table.delegate_mut().set_more(None));
    }

    pub fn run(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let sql = match editor.selected_range().is_empty() {
            true => editor.value().to_string(),
            false => editor.selected_text().to_string(),
        };
        if sql.trim().is_empty() {
            return;
        }
        self.stop(cx);
        let Connection::Open(session) = &self.connection else {
            self.set_status("Connect to a database first.", true);
            return cx.notify();
        };
        if session.is_closed() {
            self.connection = Connection::None;
            self.set_status("The server closed the connection. Connect again.", true);
            return cx.notify();
        }
        let query = Rc::new(session.execute(&sql, self.page));
        let events = query.events();
        self.query = Some(query);
        self.set_status("Running…", false);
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
                    cx.notify();
                });
                if applied.is_err() {
                    return;
                }
            }
        });
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(query) = &self.query {
            query.cancel();
            self.set_status("Cancelling…", false);
            cx.notify();
        }
    }

    fn apply(&mut self, event: QueryEvent, cx: &mut Context<Self>) {
        let query = self.query.clone();
        let rows = self.table.update(cx, |table, cx| {
            cx.notify();
            match &event {
                QueryEvent::Columns(names) => {
                    table
                        .delegate_mut()
                        .start(names.iter().map(|c| c.name.clone()).collect());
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
                self.set_status(format!("{} rows so far", grouped(rows)), false);
            }
            QueryEvent::Paused => {
                self.set_status(
                    format!("First {} rows. Scroll down for more.", grouped(rows)),
                    false,
                );
            }
            QueryEvent::StatementDone(done) => {
                self.set_status(format!("{} rows", grouped(done.rows as usize)), false);
            }
            QueryEvent::Finished { elapsed } => {
                let ms = elapsed.as_secs_f64() * 1000.;
                self.set_status(format!("{} · {ms:.0} ms", self.status), false);
                self.query = None;
            }
            QueryEvent::Failed(error) => {
                let message = error.message;
                if rows == 0 {
                    self.table.update(cx, |table, cx| {
                        table.delegate_mut().show_message(message.clone());
                        table.refresh(cx);
                    });
                }
                self.set_status(message.lines().next().unwrap_or_default().to_owned(), true);
                self.query = None;
            }
            QueryEvent::Columns(_) | QueryEvent::Notice(_) => {}
        }
    }
}

fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.is_running();
        let connection = match &self.connection {
            Connection::Open(session) => h_flex()
                .flex_1()
                .gap_2()
                .child(div().flex_1().truncate().child(session.label().to_owned()))
                .child(
                    Button::new("disconnect")
                        .label("Disconnect")
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.disconnect(cx))),
                ),
            state => h_flex()
                .flex_1()
                .gap_2()
                .child(Input::new(&self.url).small().aria_label("Database URL"))
                .child(
                    Button::new("connect")
                        .label("Connect")
                        .small()
                        .loading(matches!(state, Connection::Connecting))
                        .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                ),
        };
        let toolbar = h_flex()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(connection)
            .child(
                Button::new("run")
                    .label("Run")
                    .primary()
                    .small()
                    .tooltip("Run the selection, or everything (Ctrl+Enter)")
                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
            )
            .child(
                Button::new("cancel")
                    .label("Cancel")
                    .small()
                    .disabled(!running)
                    .tooltip("Stop the running query (Ctrl+F2)")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            );
        let status = div()
            .id("status")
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
            .child(self.status.clone());

        v_flex()
            .key_context("Otterbase")
            .on_action(cx.listener(|this, _: &RunQuery, _, cx| this.run(cx)))
            .on_action(cx.listener(|this, _: &CancelQuery, _, cx| this.cancel(cx)))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(toolbar)
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("panels")
                        .child(
                            resizable_panel()
                                .size(px(280.))
                                .child(Editor::new(&self.editor).h(relative(1.)).bordered(false)),
                        )
                        .child(
                            resizable_panel()
                                .child(DataTable::new(&self.table).bordered(false).small()),
                        ),
                ),
            )
            .child(status)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn groups_digits() {
        assert_eq!(super::grouped(0), "0");
        assert_eq!(super::grouped(999), "999");
        assert_eq!(super::grouped(1_234_567), "1,234,567");
    }
}
