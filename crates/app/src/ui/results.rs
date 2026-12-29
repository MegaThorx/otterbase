use std::rc::Rc;

use gpui_kit::{component::table::TableState, prelude::*, *};
use otterbase_core::{Origin, Query, QueryEvent, Request, Session, data};
use uuid::Uuid;

use super::{
    ResultGrid, count,
    grid::{GridEvent, GridView, SavedLayout, Source, TabSession},
    grouped,
};
use crate::{features::table_data, state::State};

/// Runs SQL and shows what comes back, with a line about how it went.
pub struct Results {
    /// Everything around the rows: changes, filters, the panel.
    pub grid: Entity<GridView>,
    pub table: Entity<TableState<ResultGrid>>,
    query: Option<Rc<Query>>,
    /// Reads the events of the current query. Replacing it stops the old one.
    reader: Task<()>,
    /// Finds out which table the rows are from.
    resolving: Task<()>,
    tab: Option<Rc<TabSession>>,
    /// Dropped once the settings of the session are known.
    settling: Option<async_channel::Sender<()>>,
    /// Why the rows can't be changed, whatever table they are from.
    lock: Option<&'static str>,
    connection: Option<Uuid>,
    sql: String,
    load: Option<TableLoad>,
    is_table: bool,
    /// The server had no more rows than those that are here.
    is_complete: bool,
}

/// The rows of one table, asked for by the app.
pub struct TableLoad {
    pub sql: String,
    pub page: usize,
    /// The columns after these are only there to tell rows apart.
    pub columns: usize,
    /// See [`TableQuery::cut_after`](data::TableQuery::cut_after).
    pub cut_flags: Option<usize>,
    pub source: Source,
    pub layout: SavedLayout,
}

impl Results {
    /// For results of queries.
    pub fn new(message: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_grid(message, false, window, cx)
    }

    /// For rows of a table, which the server filters and sorts.
    pub fn of_table(message: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_grid(message, true, window, cx)
    }

    fn with_grid(
        message: &str,
        on_server: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let grid = cx.new(|cx| GridView::new(message, on_server, window, cx));
        let table = grid.read(cx).table.clone();
        if !on_server {
            cx.subscribe_in(&grid, window, Self::follow).detach();
        }
        Self {
            grid,
            table,
            query: None,
            reader: Task::ready(()),
            resolving: Task::ready(()),
            tab: None,
            settling: None,
            lock: None,
            connection: None,
            sql: String::new(),
            load: None,
            is_table: on_server,
            is_complete: false,
        }
    }

    /// Rows of tables that a result refers to open in a tab of their own.
    fn follow(
        &mut self,
        _: &Entity<GridView>,
        event: &GridEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let (GridEvent::Follow { table, filter }, Some(connection)) = (event, self.connection) {
            let (table, filter) = (table.clone(), filter.clone());
            window.defer(cx, move |window, cx| {
                table_data::open(connection, table, filter, window, cx);
            });
        }
    }

    /// What the rows were asked for with, and how many of its columns belong
    /// to them. The others are only there to tell rows apart.
    pub fn statement(&self) -> (String, Option<usize>) {
        match &self.load {
            Some(load) => (load.sql.clone(), Some(load.columns)),
            None => (self.sql.clone(), None),
        }
    }

    #[allow(dead_code, reason = "for views with a single result")]
    /// How many rows there are, if all of them are here.
    pub fn all_rows(&self, cx: &App) -> Option<usize> {
        self.is_complete.then(|| self.grid.read(cx).loaded(cx))
    }

    pub fn is_running(&self) -> bool {
        self.query.is_some()
    }

    fn say(&self, status: impl Into<SharedString>, is_failure: bool, cx: &mut Context<Self>) {
        let status = status.into();
        self.grid
            .update(cx, |grid, cx| grid.set_status(status, is_failure, cx));
        cx.notify();
    }

    pub fn set_status(&mut self, status: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.say(status, false, cx);
    }

    /// Says what went wrong. The whole message replaces an empty grid.
    pub fn fail(&mut self, message: &str, cx: &mut Context<Self>) {
        // Rows of a table would no longer be what the filter says.
        let is_stale = self.load.take().is_some();
        if is_stale || self.table.read(cx).delegate().rows() == 0 {
            return self.replace(message, cx);
        }
        self.say_first_line(message, cx);
    }

    /// Shows a message in place of any rows.
    pub fn replace(&mut self, message: &str, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            grid.set_loading(false, cx);
            grid.show_message(message, cx);
        });
        self.say_first_line(message, cx);
    }

    fn say_first_line(&self, message: &str, cx: &mut Context<Self>) {
        let line = message.lines().next().unwrap_or_default().to_owned();
        self.say(line, true, cx);
    }

    /// Drops the current query, which also cancels it on the server.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.reader = Task::ready(());
        self.query = None;
        self.table
            .update(cx, |table, _| table.delegate_mut().set_more(None));
        self.grid.update(cx, |grid, cx| grid.set_loading(false, cx));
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

    /// Reads rows of a table. Those on the screen stay until new ones are
    /// there.
    pub fn load(&mut self, session: &Session, load: TableLoad, cx: &mut Context<Self>) {
        let request = Request {
            sql: load.sql.clone(),
            origin: Origin::App,
            page: load.page,
            begin: None,
        };
        self.begin(session, request, "Loading…", cx);
        self.load = Some(load);
        self.grid.update(cx, |grid, cx| grid.set_loading(true, cx));
    }

    fn begin(
        &mut self,
        session: &Session,
        request: Request,
        status: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.stop(cx);
        self.resolving = Task::ready(());
        let query = Rc::new(session.run(request));
        let events = query.events();
        self.query = Some(query);
        self.set_status(status, cx);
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
            // Whatever ran it is gone without a word, as after a panic there.
            let _ = this.update(cx, |this, cx| {
                if this.query.take().is_some() {
                    this.table
                        .update(cx, |table, _| table.delegate_mut().set_more(None));
                    this.fail("The query ended unexpectedly. Run it again.", cx);
                    this.grid.update(cx, |grid, cx| grid.arrived(cx));
                }
            });
        });
    }

    /// Shows one result of a query whose events somebody else reads and hands
    /// to [`Results::apply`]. `sql` is the statement it comes from.
    pub fn attach(
        &mut self,
        tab: Rc<TabSession>,
        sql: String,
        query: Rc<Query>,
        lock: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        self.stop(cx);
        self.load = None;
        self.resolving = Task::ready(());
        self.connection = Some(tab.connection());
        let (settling, settled) = async_channel::bounded(1);
        self.settling = Some(settling);
        // These count if the connection is lost before the query is over.
        let settings = tab.settings();
        self.grid
            .update(cx, |grid, _| grid.wait_for_settings(settled, settings));
        self.tab = Some(tab);
        self.sql = sql;
        self.lock = lock;
        self.query = Some(query);
    }

    /// The tab gave up its session. The rows stay as they are.
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.resolving = Task::ready(());
        self.settling = None;
        self.grid.update(cx, |grid, cx| {
            if !grid.is_resolved() {
                grid.set_source(Err("The connection was closed.".into()), None, cx);
            }
        });
    }

    pub fn apply(&mut self, event: QueryEvent, cx: &mut Context<Self>) {
        match event {
            QueryEvent::Columns(columns) => {
                if let Some(load) = self.load.take() {
                    let mut shown = columns;
                    shown.truncate(load.columns);
                    // A value that may be cut arrives as mere text.
                    for (ix, shown) in shown.iter_mut().enumerate() {
                        if let Some(known) = load.source.column(ix) {
                            shown.type_name = known.type_name.clone();
                            shown.category = known.category;
                        }
                    }
                    self.grid.update(cx, |grid, cx| {
                        grid.set_loading(false, cx);
                        grid.start(&shown, load.cut_flags, cx);
                        grid.set_layout(&load.layout, cx);
                        grid.set_source(Ok(load.source), None, cx);
                    });
                } else {
                    self.grid
                        .update(cx, |grid, cx| grid.start(&columns, None, cx));
                    self.resolve(columns, cx);
                }
            }
            QueryEvent::Rows(batch) => {
                let rows = self.table.update(cx, |table, cx| {
                    cx.notify();
                    table.delegate_mut().push(batch);
                    table.delegate().rows()
                });
                self.set_status(format!("{} so far", count(rows, "row", "rows")), cx);
            }
            QueryEvent::Paused => {
                let query = self.query.clone();
                let rows = self.table.update(cx, |table, cx| {
                    cx.notify();
                    table.delegate_mut().set_more(query);
                    table.delegate().rows()
                });
                let rows = grouped(rows);
                self.set_status(format!("First {rows} rows. Scroll down for more."), cx);
                self.grid.update(cx, |grid, cx| grid.arrived(cx));
            }
            QueryEvent::StatementDone(done) => {
                let rows = self.table.read(cx).delegate().rows();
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
                self.is_complete = done.cut_off.is_none();
                self.set_status(status, cx);
                self.table
                    .update(cx, |table, _| table.delegate_mut().set_more(None));
                self.grid.update(cx, |grid, cx| grid.arrived(cx));
            }
            QueryEvent::Finished { elapsed } => {
                let ms = elapsed.as_secs_f64() * 1000.;
                let status = self.grid.read(cx).status();
                self.set_status(format!("{status} in {ms:.0} ms"), cx);
                self.query = None;
                if !self.is_table {
                    self.remember_settings(cx);
                }
            }
            QueryEvent::Failed(error) => {
                self.query = None;
                self.table
                    .update(cx, |table, _| table.delegate_mut().set_more(None));
                self.fail(&error.message, cx);
                self.grid.update(cx, |grid, cx| grid.arrived(cx));
                if !self.is_table {
                    self.remember_settings(cx);
                }
            }
            QueryEvent::Notice(_) => {}
        }
    }

    /// Finds out whether the rows can be changed.
    fn resolve(&mut self, columns: Vec<otterbase_core::ColumnInfo>, cx: &mut Context<Self>) {
        let connections = State::global(cx).connections.read(cx);
        let connection = self.connection.and_then(|id| connections.connection(id));
        let (Some(connection), Some(tab)) = (connection.cloned(), self.tab.clone()) else {
            return;
        };
        let (sql, lock) = (self.sql.clone(), self.lock);
        let grid = self.grid.downgrade();
        self.resolving = cx.spawn(async move |_, cx| {
            let found = Source::of_query(&connection, &tab, columns, &sql).await;
            let _ = grid.update(cx, |grid, cx| match found {
                Ok((mut source, columns)) => {
                    if let (Some(why), Ok(_)) = (lock, &source.target) {
                        source.lock(why);
                    }
                    grid.set_source(Ok(source), Some(columns), cx);
                }
                Err((why, columns)) => grid.set_source(Err(why), Some(columns), cx),
            });
        });
    }

    /// Takes down how the session writes values. If that is different when
    /// they are saved, they could mean something else.
    fn remember_settings(&mut self, cx: &mut Context<Self>) {
        let settling = self.settling.take();
        let Some(tab) = self.tab.clone() else {
            return;
        };
        let Some(session) = tab.get() else {
            return;
        };
        let grid = self.grid.downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(settings) = data::text_settings(&session).await {
                tab.set_settings(Some(settings.clone()));
                let _ = grid.update(cx, |grid, _| grid.set_settings(settings));
            }
            drop(settling);
        })
        .detach();
    }
}

impl Focusable for Results {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.grid.focus_handle(cx)
    }
}

impl Render for Results {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.grid.clone())
    }
}
