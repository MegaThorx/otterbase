use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Connection, Session,
    catalog::{ObjectName, RelationKind},
    data::{Filter, Sort, TableDetails, TableQuery},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    features::query::PAGE_ROWS,
    registry::{Document, DocumentEvent, Saved},
    state::{
        State,
        connections::{ConnectionState, ConnectionsEvent},
    },
    ui::{
        self, Results, TableLoad,
        grid::{GridEvent, SavedLayout, Source, Worker},
    },
};

/// Longer values are only read in full when somebody looks at them.
const CUT_AFTER: usize = 5_000;

/// So many tables can be gone back to.
const MAX_BACK: usize = 50;

/// A table and what is shown of it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Place {
    table: ObjectName,
    filter: Filter,
    sort: Vec<Sort>,
    layout: SavedLayout,
}

pub(super) fn saved(connection: Uuid, table: ObjectName, filter: Filter) -> Saved {
    let place = Place {
        table,
        filter,
        ..Place::default()
    };
    Saved {
        connection: Some(connection),
        state: serde_json::to_value(place).unwrap_or_default(),
        ..Saved::default()
    }
}

enum Count {
    Unknown,
    /// Dropping it stops the server as well.
    Running(#[allow(dead_code, reason = "runs while it is kept")] Task<()>),
    Exact(u64),
    Failed(SharedString),
}

/// The sessions of this tab.
#[derive(Clone)]
struct Link {
    connection: Connection,
    /// Reads the rows, and waits on the server while more are there.
    browse: Session,
    /// Saves and looks things up meanwhile.
    worker: Worker,
    /// Counting can take minutes, so nothing else waits for it.
    counter: Worker,
    /// How the session writes values.
    settings: Option<Vec<String>>,
}

pub struct TableData {
    connection: Option<Uuid>,
    place: Place,
    back: Vec<Place>,
    forward: Vec<Place>,
    pub results: Entity<Results>,
    link: Option<Link>,
    details: Option<Arc<TableDetails>>,
    /// Gets the rows on their way. Dropping it stops that.
    loading: Option<Task<()>>,
    /// Whether anybody asked for rows since the tab came back.
    is_wanted: bool,
    /// Another program changed the database since the rows were read.
    is_old: bool,
    count: Count,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DocumentEvent> for TableData {}

impl Document for TableData {
    const KIND: &'static str = "table";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let place: Place = serde_json::from_value(saved.state).unwrap_or_default();
        let results = cx.new(|cx| Results::of_table("", window, cx));
        let grid = results.read(cx).grid.clone();
        let connections = State::global(cx).connections.clone();
        let subscriptions = vec![
            cx.observe(&results, |_, _, cx| cx.notify()),
            cx.subscribe_in(&grid, window, |this, grid, event, window, cx| match event {
                GridEvent::Changed => cx.emit(DocumentEvent::Changed),
                GridEvent::Requery => {
                    let (filter, sort) = {
                        let grid = grid.read(cx);
                        (grid.filter().clone(), grid.sort(cx))
                    };
                    this.keep_layout(cx);
                    if this.place.filter != filter {
                        this.count = Count::Unknown;
                    }
                    (this.place.filter, this.place.sort) = (filter, sort);
                    this.load(false, cx);
                    cx.emit(DocumentEvent::Changed);
                }
                GridEvent::Follow { table, filter } => {
                    let place = Place {
                        table: table.clone(),
                        filter: filter.clone(),
                        ..Place::default()
                    };
                    this.leave(window, cx, move |this| {
                        let old = std::mem::replace(&mut this.place, place.clone());
                        this.back.push(old);
                        if this.back.len() > MAX_BACK {
                            this.back.remove(0);
                        }
                        this.forward.clear();
                    });
                }
                GridEvent::DrillDown | GridEvent::NeedsSession => {}
            }),
            cx.subscribe(&connections, |this, _, event, cx| match event {
                ConnectionsEvent::Closed { id, .. } if this.connection == Some(*id) => {
                    this.disconnect(cx);
                }
                ConnectionsEvent::Opened(id) if this.connection == Some(*id) => {
                    let connections = State::global(cx).connections.read(cx);
                    if let Some(connection) = connections.connection(*id) {
                        let grid = this.results.read(cx).grid.read(cx);
                        grid.reconnected(connection);
                    }
                    cx.notify();
                }
                ConnectionsEvent::Outside {
                    id,
                    by_others: true,
                    ..
                } if this.connection == Some(*id) => {
                    this.is_old = this.is_wanted;
                    cx.notify();
                }
                ConnectionsEvent::Changed | ConnectionsEvent::Opened(_) => cx.notify(),
                _ => {}
            }),
        ];
        Self {
            connection: saved.connection,
            place,
            back: Vec::new(),
            forward: Vec::new(),
            results,
            link: None,
            details: None,
            loading: None,
            is_wanted: false,
            is_old: false,
            count: Count::Unknown,
            _subscriptions: subscriptions,
        }
    }

    fn save(&self, cx: &App) -> Saved {
        let mut place = self.place.clone();
        if self.details.is_some() {
            place.layout = self.results.read(cx).grid.read(cx).layout(cx);
        }
        Saved {
            connection: self.connection,
            state: serde_json::to_value(place).unwrap_or_default(),
            ..Saved::default()
        }
    }

    fn title(&self, _: &App) -> SharedString {
        self.place.table.name.clone().into()
    }

    fn icon(&self) -> IconName {
        IconName::Table2
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }

    fn closing(&self, cx: &App) -> Option<SharedString> {
        let table = &self.place.table.name;
        (!self.is_kept(cx)).then(|| format!("“{table}” has changed rows that aren't saved.").into())
    }

    fn is_kept(&self, cx: &App) -> bool {
        !self.results.read(cx).grid.read(cx).is_unsaved(cx)
    }
}

/// Everything needed to ask for rows.
struct Ready {
    link: Link,
    details: Arc<TableDetails>,
}

impl TableData {
    /// The table with what the user chose to see of it.
    pub fn source(&self) -> otterbase_core::transfer::Source {
        otterbase_core::transfer::Source::Table {
            table: self.place.table.clone(),
            columns: Vec::new(),
            filter: self.place.filter.clone(),
            sort: self.place.sort.clone(),
        }
    }

    /// Whether rows were asked for so far.
    pub(super) fn has_rows(&self) -> bool {
        self.is_wanted
    }

    pub fn table(&self) -> &ObjectName {
        &self.place.table
    }

    /// Takes over how the user arranged the columns.
    fn keep_layout(&mut self, cx: &App) {
        if self.details.is_some() {
            self.place.layout = self.results.read(cx).grid.read(cx).layout(cx);
        }
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.link = None;
        self.count = Count::Unknown;
        let was_loading = self.loading.take().is_some();
        self.results.update(cx, |results, cx| {
            if results.is_running() || was_loading {
                results.stop(cx);
            }
            results.set_status(
                "The connection was closed. Read the rows again to go on.",
                cx,
            );
        });
        cx.notify();
    }

    /// Goes to another place, unless that would lose changes and the user
    /// doesn't want it. Then it reads the rows there.
    fn leave(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        go: impl Fn(&mut Self) + 'static,
    ) {
        let grid = self.results.read(cx).grid.clone();
        let this = cx.weak_entity();
        let go = Rc::new(go);
        window.defer(cx, move |window, cx| {
            grid.update(cx, |grid, cx| {
                grid.when_saved(window, cx, move |_, _, cx| {
                    let (this, go) = (this.clone(), go.clone());
                    // The grid is in use until this returns.
                    cx.defer(move |cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.keep_layout(cx);
                            go(this);
                            this.load(true, cx);
                            cx.emit(DocumentEvent::Changed);
                        });
                    });
                });
            });
        });
    }

    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.back.is_empty() {
            self.leave(window, cx, |this| {
                if let Some(place) = this.back.pop() {
                    let old = std::mem::replace(&mut this.place, place);
                    this.forward.push(old);
                }
            });
        }
    }

    pub fn forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.forward.is_empty() {
            self.leave(window, cx, |this| {
                if let Some(place) = this.forward.pop() {
                    let old = std::mem::replace(&mut this.place, place);
                    this.back.push(old);
                }
            });
        }
    }

    /// Reads the table and its rows again.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx, |_| {});
    }

    fn fail(&mut self, message: &str, cx: &mut Context<Self>) {
        self.loading = None;
        self.results.update(cx, |results, cx| {
            results.stop(cx);
            results.replace(message, cx);
        });
        cx.notify();
    }

    /// Asks for the rows. `again` also looks at the table itself again, whose
    /// columns could be different by now.
    pub fn load(&mut self, again: bool, cx: &mut Context<Self>) {
        self.is_wanted = true;
        self.is_old = false;
        let Some(id) = self.connection else {
            return self.fail("This tab has no connection.", cx);
        };
        let connections = State::global(cx).connections.clone();
        if connections.read(cx).profile(id).is_none() {
            return self.fail("The connection of this tab is gone.", cx);
        }
        self.results.update(cx, |results, cx| {
            results.stop(cx);
            results.set_status("Loading…", cx);
            let grid = results.grid.clone();
            grid.update(cx, |grid, cx| grid.set_loading(true, cx));
        });
        if again {
            self.count = Count::Unknown;
        }
        let link = self.link.clone().filter(|link| !link.browse.is_closed());
        let details = self.details.clone().filter(|_| !again);
        let table = self.place.table.clone();
        let opened = link
            .is_none()
            .then(|| connections.update(cx, |connections, cx| connections.open(id, cx)));
        self.loading = Some(cx.spawn(async move |this, cx| {
            let ready = async {
                let link = match (link, opened) {
                    (Some(link), _) => link,
                    (None, Some(opened)) => connect(opened).await?,
                    (None, None) => return Err("The connection was closed.".into()),
                };
                let details = match details {
                    Some(details) => details,
                    None => match link.connection.describe_table(&table).recv().await {
                        Ok(Ok(Some(details))) => Arc::new(details),
                        Ok(Ok(None)) => {
                            return Err(format!("“{}” doesn't exist any more.", table.name));
                        }
                        Ok(Err(error)) => return Err(error.message),
                        Err(_) => return Err("The connection was closed.".into()),
                    },
                };
                Ok(Ready { link, details })
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                match ready {
                    Ok(ready) => this.run(ready, cx),
                    Err(message) => this.fail(&message, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn run(&mut self, Ready { link, details }: Ready, cx: &mut Context<Self>) {
        self.link = Some(link.clone());
        self.details = Some(details.clone());
        let dialect = link.connection.dialect();
        let columns = details.columns();
        // A key is a better way to find a row, and views have no addresses.
        let can_have_address = details.keys.is_empty()
            && matches!(
                details.relation.kind,
                RelationKind::Table | RelationKind::PartitionedTable
            );
        let row_address = match can_have_address {
            true => details.row_address(dialect),
            false => Vec::new(),
        };
        let with_address = !row_address.is_empty();
        let is_known = |name: &str| columns.iter().any(|column| column.name == name);
        self.place.sort.retain(|sort| is_known(&sort.column));
        let query = TableQuery {
            table: details.name.clone(),
            columns: columns.clone(),
            filter: self.place.filter.clone(),
            sort: self.place.sort.clone(),
            index: details.index_for(&self.place.sort),
            address: row_address,
            cut_after: Some(CUT_AFTER),
        };
        let sort = query.sort.iter().filter_map(|sort| {
            let place = columns
                .iter()
                .position(|column| column.name == sort.column)?;
            Some((place, sort.descending))
        });
        let sort: Vec<_> = sort.collect();
        let filter = self.place.filter.clone();
        self.results
            .read(cx)
            .grid
            .clone()
            .update(cx, |grid, cx| grid.expect_query(filter, sort, cx));
        let sql = match query.select(dialect) {
            Ok(sql) => sql,
            Err(message) => return self.fail(&message, cx),
        };
        let expressions = query.expressions(dialect);
        let address = with_address.then_some(columns.len());
        let names = columns.iter().map(|column| Some(column.name.clone()));
        let mut source = Source::new(
            dialect,
            (*details).clone(),
            names.collect(),
            expressions.clone(),
            address,
            link.worker.clone(),
        );
        source.settings = link.settings.clone();
        if link.browse.is_read_only() {
            source.refuse();
        }
        let load = TableLoad {
            sql,
            page: PAGE_ROWS.get(cx) as usize,
            columns: columns.len(),
            cut_flags: Some(expressions.len() - 1),
            source,
            layout: self.place.layout.clone(),
        };
        self.results
            .update(cx, |results, cx| results.load(&link.browse, load, cx));
    }

    /// Asks the server how many rows meet the filter.
    pub fn count(&mut self, cx: &mut Context<Self>) {
        let (Some(link), Some(details)) = (self.link.clone(), self.details.clone()) else {
            return;
        };
        let query = TableQuery {
            table: details.name.clone(),
            columns: details.columns(),
            filter: self.place.filter.clone(),
            ..TableQuery::default()
        };
        let sql = match query.count(link.connection.dialect()) {
            Ok(sql) => sql,
            Err(message) => {
                self.count = Count::Failed(message.into());
                return cx.notify();
            }
        };
        let work = cx.spawn(async move |this, cx| {
            let result = async {
                let session = link.counter.session().await?;
                let rows = session.fetch(&sql).await.map_err(|error| error.message)?;
                let count = rows.iter().next().and_then(|row| row.text(0).parse().ok());
                count.ok_or_else(|| "The database gave no number.".to_owned())
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.count = match result {
                    Ok(count) => Count::Exact(count),
                    Err(message) => Count::Failed(message.into()),
                };
                cx.notify();
            });
        });
        self.count = Count::Running(work);
        cx.notify();
    }

    /// How many rows there are, as far as anybody knows.
    pub fn count_text(&self, cx: &App) -> Option<String> {
        let is_whole = self.place.filter.is_empty();
        let number = |count: u64| ui::count(count as usize, "row", "rows");
        match &self.count {
            Count::Unknown => self
                .details
                .as_ref()
                .filter(|_| is_whole)
                .and_then(|details| details.relation.estimated_rows)
                // The server's guess can be from before most rows came.
                .filter(|count| *count >= self.results.read(cx).grid.read(cx).loaded(cx) as u64)
                .map(|count| format!("About {}", number(count))),
            Count::Running(_) => Some("Counting…".into()),
            Count::Exact(count) if is_whole => Some(number(*count)),
            Count::Exact(count) => Some(format!("{} meet the filter", number(*count))),
            Count::Failed(message) => Some(message.to_string()),
        }
    }

    /// Whether rows are on their way.
    pub fn is_busy(&self, cx: &App) -> bool {
        self.loading.is_some() || self.results.read(cx).is_running()
    }

    fn count_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let text = self.count_text(cx);
        let label = match &self.count {
            Count::Running(_) => "Stop",
            _ => "Count",
        };
        let is_running = matches!(self.count, Count::Running(_));
        h_flex()
            .min_w_0()
            .gap_1()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .children(text.map(|text| div().id("row-count").min_w_0().truncate().child(text)))
            .child(
                Button::new("count")
                    .label(label)
                    .xsmall()
                    .ghost()
                    .disabled(self.link.is_none())
                    .tooltip(match is_running {
                        true => "Stop counting",
                        false => "Count the rows exactly. This can take long for large tables.",
                    })
                    .on_click(cx.listener(move |this, _, _, cx| match is_running {
                        true => {
                            this.count = Count::Unknown;
                            cx.notify();
                        }
                        false => this.count(cx),
                    })),
            )
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connections = State::global(cx).connections.read(cx);
        let profile = self.connection.and_then(|id| connections.profile(id));
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let button = |id: &'static str, icon, tip: &'static str| {
            Button::new(id)
                .icon(icon)
                .small()
                .ghost()
                .tooltip(tip)
                .accessibility_label(tip)
        };
        let is_busy = self.is_busy(cx);
        let right = h_flex()
            .gap_2()
            .flex_shrink_0()
            .text_sm()
            .children(
                profile
                    .and_then(|profile| profile.color)
                    .map(|color| ui::color_dot(color, cx)),
            )
            .children(profile.map(|profile| profile.name.clone()));
        h_flex()
            .flex_shrink_0()
            .h(px(36.))
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .child(
                button("table-back", IconName::ArrowLeft, "Back")
                    .disabled(self.back.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
            )
            .child(
                button("table-forward", IconName::ArrowRight, "Forward")
                    .disabled(self.forward.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.forward(window, cx))),
            )
            .child(
                button("table-refresh", IconName::RefreshCw, "Read rows again (F5)")
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .when(is_busy, |bar| {
                bar.child(
                    button("table-stop", IconName::CircleStop, "Stop loading").on_click(
                        cx.listener(|this, _, _, cx| {
                            match this.loading.take() {
                                Some(_) => this.fail("Cancelled before it started.", cx),
                                None => this.results.update(cx, |results, cx| results.cancel(cx)),
                            }
                            cx.notify();
                        }),
                    ),
                )
            })
            .child(
                h_flex()
                    .min_w_0()
                    .px_1()
                    .text_sm()
                    .child(
                        div()
                            .text_color(muted)
                            .child(format!("{}.", self.place.table.schema)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.place.table.name.clone()),
                    ),
            )
            .child(self.count_view(cx))
            .child(div().flex_1())
            .child(right)
    }
}

async fn connect(
    opened: async_channel::Receiver<Result<Connection, otterbase_core::ConnectError>>,
) -> Result<Link, String> {
    let closed = |_| "The connection was closed.".to_owned();
    let connection = opened
        .recv()
        .await
        .map_err(closed)?
        .map_err(|error| error.message)?;
    let browse = connection.open_session().recv().await;
    let browse = browse.map_err(closed)?.map_err(|error| error.message)?;
    if let Some(sql) = connection.dialect().prepare_browsing() {
        browse.fetch(sql).await.map_err(|error| error.message)?;
    }
    Ok(Link {
        worker: Worker::own(connection.clone()),
        counter: Worker::own(connection.clone()),
        settings: otterbase_core::data::text_settings(&browse).await.ok(),
        connection,
        browse,
    })
}

impl Focusable for TableData {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.results.focus_handle(cx)
    }
}

impl Render for TableData {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_wanted {
            // A tab that came back reads its rows once somebody looks at it,
            // but it doesn't connect by itself.
            let connections = State::global(cx).connections.read(cx);
            let state = self.connection.map(|id| connections.state(id));
            if state == Some(ConnectionState::Open) {
                self.is_wanted = true;
                let this = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = this.update(cx, |this, cx| this.load(true, cx));
                });
            }
        }
        let body = match self.is_wanted {
            true => self.results.clone().into_any_element(),
            false => v_flex()
                .id("table-asleep")
                .track_focus(&self.focus_handle(cx))
                .size_full()
                .p_4()
                .gap_3()
                .items_start()
                .text_color(cx.theme().muted_foreground)
                .child("The rows aren't loaded yet.")
                .child(
                    Button::new("load-rows")
                        .label("Connect and load")
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.load(true, cx))),
                )
                .into_any_element(),
        };
        v_flex()
            .key_context("TableData")
            .size_full()
            .child(self.toolbar(cx))
            .when(self.is_old, |this| {
                this.child(ui::banner_with(
                    "Another program changed the database since these rows were read.",
                    false,
                    Button::new("read-again")
                        .label("Read again")
                        .small()
                        .outline()
                        .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                    cx,
                ))
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}
