use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Sizable as _, h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Origin, QueryError, QueryEvent, Request, TypeCategory,
    chart::{
        Aggregate, Bucket, Chart, ChartData, ChartKind, ChartSpec, Look, MAX_SERIES, Plot, Values,
        prepare,
    },
    dialect::Risk,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    features::query,
    guard,
    registry::{Document, DocumentEvent, Saved},
    state::{State, notices},
    ui::{self, ActiveLook as _, ChartView, Letters as _, Scene},
};

/// Rows that are read again for a chart.
const ROWS: usize = 200_000;

const LOOK: Look = Look {
    legend: true,
    names: true,
    is_small: false,
};

/// The size of a chart in a file.
const FILE: (f32, f32) = (1200., 700.);

pub(super) fn state(columns: Option<usize>) -> Value {
    json!({ "columns": columns })
}

/// A tab with a chart of the rows of a statement.
pub struct ChartDocument {
    connection: Option<Uuid>,
    sql: String,
    /// How many columns of the statement count.
    columns: Option<usize>,
    /// What the user chose, or what was suggested.
    spec: Option<ChartSpec>,
    data: Option<Arc<ChartData>>,
    chart: Entity<ChartView>,
    /// Reads rows, or puts them together for the chart.
    work: Option<Task<()>>,
    error: Option<SharedString>,
    focus: FocusHandle,
}

impl EventEmitter<DocumentEvent> for ChartDocument {}

impl Document for ChartDocument {
    const KIND: &'static str = "chart";

    fn open(saved: Saved, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = |name: &str| saved.state.get(name).cloned().unwrap_or_default();
        Self {
            connection: saved.connection,
            columns: serde_json::from_value(field("columns")).unwrap_or_default(),
            spec: serde_json::from_value(field("spec")).unwrap_or_default(),
            sql: saved.text,
            data: None,
            chart: cx.new(|_| ChartView::new(LOOK)),
            work: None,
            error: None,
            focus: cx.focus_handle(),
        }
    }

    fn save(&self, _: &App) -> Saved {
        Saved {
            connection: self.connection,
            state: json!({ "columns": self.columns, "spec": self.spec }),
            text: self.sql.clone(),
        }
    }

    fn title(&self, _: &App) -> SharedString {
        let line = query::one_line(&self.sql);
        match line.is_empty() {
            true => "Chart".into(),
            false => format!("Chart: {}", line.chars().take(24).collect::<String>()).into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::ChartColumn
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl ChartDocument {
    #[cfg(test)]
    pub fn is_drawn(&self, cx: &App) -> bool {
        self.work.is_none() && !self.chart.read(cx).chart().series.is_empty()
    }

    /// Gets rows from a slow function and draws them.
    pub fn read(
        &mut self,
        cx: &mut Context<Self>,
        read: impl FnOnce() -> ChartData + Send + 'static,
    ) {
        let read = cx.background_spawn(async move { read() });
        self.work = Some(cx.spawn(async move |this, cx| {
            let data = read.await;
            let _ = this.update(cx, |this, cx| this.got(data, cx));
        }));
        cx.notify();
    }

    fn got(&mut self, data: ChartData, cx: &mut Context<Self>) {
        let width = data.columns.len();
        // The statement may give other columns than last time.
        let fits = |spec: &ChartSpec| {
            let columns = [spec.x, spec.group].into_iter().flatten();
            columns.chain(spec.y.iter().copied()).all(|ix| ix < width)
        };
        if !self.spec.as_ref().is_some_and(fits) {
            self.spec = Some(data.suggest());
        }
        self.error = None;
        self.data = Some(Arc::new(data));
        self.draw(cx);
        cx.emit(DocumentEvent::Changed);
    }

    /// Puts the rows together as the user wants it.
    fn draw(&mut self, cx: &mut Context<Self>) {
        let (Some(data), Some(mut spec)) = (self.data.clone(), self.spec.clone()) else {
            return;
        };
        if spec.kind == ChartKind::Pie {
            // Its slices are the colors. The choice is kept for other kinds.
            spec.group = None;
        }
        let chart = cx.background_spawn(async move {
            let mut chart = prepare(&data, &spec);
            if data.has_more {
                chart.notes.insert(
                    0,
                    format!(
                        "Only the first {} rows are drawn. The result has more.",
                        ui::grouped(data.rows)
                    ),
                );
            }
            chart
        });
        self.work = Some(cx.spawn(async move |this, cx| {
            let chart = chart.await;
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                this.chart.update(cx, |view, cx| view.set(chart, cx));
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn change(&mut self, change: impl FnOnce(&mut ChartSpec), cx: &mut Context<Self>) {
        if let Some(spec) = &mut self.spec {
            change(spec);
            self.draw(cx);
            cx.emit(DocumentEvent::Changed);
        }
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.work = None;
        self.error = Some(error.into());
        cx.notify();
    }

    /// Runs the statement again, on a session of its own.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.connection.filter(|_| !self.sql.is_empty()) else {
            return;
        };
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |connections, cx| connections.open(id, cx));
        let (sql, columns) = (self.sql.clone(), self.columns);
        self.work = Some(cx.spawn(async move |this, cx| {
            let data = async {
                let stopped = || QueryError::new("Connecting was stopped.");
                let failed = |error: otterbase_core::ConnectError| QueryError::new(error.message);
                let open = opened.recv().await.map_err(|_| stopped())?;
                let connection = open.map_err(failed)?;
                // A chart is no place to change something by accident.
                if connection.dialect().risk(&sql) != Risk::Reads {
                    return Err(QueryError::new(
                        "This statement changes data. Run it in an editor and draw the result.",
                    ));
                }
                if !cx.update(|cx| guard::allows(id, &sql, cx)).await {
                    return Ok(None);
                }
                let session = connection.open_session().recv().await;
                let session = session.map_err(|_| stopped())?.map_err(failed)?;
                let request = Request {
                    sql,
                    origin: Origin::User,
                    page: ROWS,
                    begin: None,
                };
                read(session.run(request), columns, cx).await.map(Some)
            };
            let data: Result<Option<ChartData>, QueryError> = data.await;
            let _ = this.update(cx, |this, cx| match data {
                Ok(Some(data)) => this.got(data, cx),
                Ok(None) => {
                    this.work = None;
                    cx.notify();
                }
                Err(error) => this.fail(error.to_string(), cx),
            });
        }));
        cx.notify();
    }

    fn save_file(&mut self, cx: &mut Context<Self>) {
        let title = query::one_line(&self.sql);
        let title: String = title.chars().take(90).collect();
        let chart = self.chart.read(cx).chart().clone();
        let theme = ui::chart_theme(cx);
        let folder = std::env::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&folder, Some("chart.svg"));
        cx.spawn(async move |_, cx| {
            let path = match chosen.await {
                Ok(Ok(Some(path))) => path,
                Ok(Err(error)) => {
                    return cx.update(|cx| {
                        let title = "The file dialog can't be shown";
                        notices::error(title, error.to_string(), cx);
                    });
                }
                _ => return,
            };
            let place = path.clone();
            let write =
                cx.background_spawn(
                    async move { std::fs::write(place, svg(&chart, &title, &theme)) },
                );
            let written = write.await;
            cx.update(|cx| match written {
                Ok(()) => notices::info("Chart saved", path.display().to_string(), cx),
                Err(error) => {
                    notices::error("The chart can't be saved", error.to_string(), cx);
                }
            });
        })
        .detach();
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bar = ui::bar();
        let rows = v_flex().flex_shrink_0();
        let (Some(data), Some(spec)) = (&self.data, &self.spec) else {
            return rows;
        };
        let names: Arc<Vec<SharedString>> = Arc::new(
            data.columns
                .iter()
                .map(|column| column.name.clone().into())
                .collect(),
        );
        let name = |ix: Option<usize>, none: &'static str| match ix {
            Some(ix) => names.get(ix).cloned().unwrap_or_default(),
            None => none.into(),
        };
        let kind = ChartKind::ALL.iter().position(|kind| *kind == spec.kind);
        let is_time = spec
            .x
            .and_then(|ix| data.columns.get(ix))
            .is_some_and(|column| matches!(column.values, Values::Time(_)));
        let is_scatter = spec.kind == ChartKind::Scatter;
        let values = match spec.y.as_slice() {
            [] => "count of rows".into(),
            [one] => name(Some(*one), ""),
            many => format!("{} columns", many.len()).into(),
        };
        let columns: Vec<_> = (0..names.len()).map(Some).collect();
        let with_none: Vec<_> = std::iter::once(None).chain(columns).collect();
        let numbers = data.numbers();
        let y = spec.y.clone();
        let this = cx.weak_entity();
        let can_stack = matches!(spec.kind, ChartKind::Bar | ChartKind::Area)
            && (spec.group.is_some() || spec.y.len() > 1);
        let pick = this.clone();
        let kinds = ui::segments(
            "kind",
            ChartKind::ALL.map(|kind| kind.name()),
            kind,
            move |ix, _, cx| {
                let _ = pick.update(cx, |this, cx| {
                    this.change(|spec| spec.kind = ChartKind::ALL[ix], cx);
                });
            },
        );
        let bar = bar
            .flex_wrap()
            .py(ui::size(8.))
            .child(kinds)
            .child(ui::gap())
            .when(self.work.is_some(), |bar| bar.child(Spinner::new().small()))
            .when(can_stack, |bar| {
                bar.child(
                    ui::checkbox("stacked", "Stacked")
                        .checked(spec.stacked)
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.change(|spec| spec.stacked = on, cx);
                        })),
                )
            })
            .when(self.connection.is_some() && !self.sql.is_empty(), |bar| {
                bar.child(
                    ui::icon_button("reload", IconName::RefreshCw, "Run it again", cx)
                        .disabled(self.work.is_some())
                        .tooltip(format!(
                            "Run the statement again and draw up to {} rows",
                            ui::grouped(ROWS)
                        ))
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
            })
            .child(
                ui::plain_button("save", "Save picture…")
                    .icon(IconName::Download)
                    .tooltip("As an SVG file")
                    .on_click(cx.listener(|this, _, _, cx| this.save_file(cx))),
            );
        let choices = h_flex()
            .flex_wrap()
            .px(ui::size(20.))
            .pb(ui::size(8.))
            .gap_x(ui::size(20.))
            .gap_y(ui::size(8.))
            .child(
                self.choice(
                    "x",
                    if spec.kind == ChartKind::Pie {
                        "Slices"
                    } else {
                        "Across"
                    },
                    name(spec.x, "row number"),
                    with_none
                        .iter()
                        .map(|ix| (*ix, name(*ix, "row number")))
                        .collect(),
                    spec.x,
                    |spec, x| spec.x = x,
                    cx,
                ),
            )
            .child(labeled(
                "Values",
                ui::select_button("y", values, cx)
                    .min_w(ui::size(150.))
                    .dropdown_menu({
                        let names = names.clone();
                        move |mut menu, _, _| {
                            let item = |label: SharedString, is_on: bool, ix: Option<usize>| {
                                let this = this.clone();
                                PopupMenuItem::new(label).checked(is_on).on_click(
                                    move |_, _, cx| {
                                        let _ =
                                            this.update(cx, |this, cx| this.toggle_value(ix, cx));
                                    },
                                )
                            };
                            menu = menu.item(item("count of rows".into(), y.is_empty(), None));
                            for ix in &numbers {
                                let label = names[*ix].clone();
                                menu = menu.item(item(label, y.contains(ix), Some(*ix)));
                            }
                            menu
                        }
                    }),
                cx,
            ))
            .when(spec.kind != ChartKind::Pie, |bar| {
                bar.child(self.choice(
                    "group",
                    "Color",
                    name(spec.group, "one"),
                    with_none.iter().map(|ix| (*ix, name(*ix, "one"))).collect(),
                    spec.group,
                    |spec, group| spec.group = group,
                    cx,
                ))
            })
            .when(!spec.y.is_empty() && !is_scatter, |bar| {
                bar.child(
                    self.choice(
                        "aggregate",
                        "Several rows",
                        spec.aggregate.name().to_lowercase().into(),
                        Aggregate::ALL
                            .map(|how| (how, how.name().to_lowercase().into()))
                            .to_vec(),
                        spec.aggregate,
                        |spec, how| spec.aggregate = how,
                        cx,
                    ),
                )
            })
            .when(is_time && !is_scatter, |bar| {
                bar.child(
                    self.choice(
                        "bucket",
                        "Time",
                        spec.bucket.name().to_lowercase().into(),
                        Bucket::ALL
                            .map(|bucket| (bucket, bucket.name().to_lowercase().into()))
                            .to_vec(),
                        spec.bucket,
                        |spec, bucket| spec.bucket = bucket,
                        cx,
                    ),
                )
            });
        rows.child(bar).child(choices)
    }

    fn toggle_value(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        self.change(
            |spec| match ix {
                None => spec.y.clear(),
                Some(ix) if spec.y.contains(&ix) => spec.y.retain(|other| *other != ix),
                // One series each, or a slice for each value of one.
                Some(ix) if spec.kind == ChartKind::Pie => spec.y = vec![ix],
                Some(ix) if spec.y.len() < MAX_SERIES => spec.y.push(ix),
                Some(_) => {}
            },
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        value: SharedString,
        options: Vec<(T, SharedString)>,
        now: T,
        set: fn(&mut ChartSpec, T),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<T> {
        let this = cx.weak_entity();
        let button = ui::select_button(id, value, cx)
            .min_w(ui::size(150.))
            .dropdown_menu(move |mut menu, _, _| {
                for (option, name) in options.clone() {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(name).checked(option == now).on_click(
                        move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.change(|spec| set(spec, option), cx);
                            });
                        },
                    ));
                }
                menu
            });
        labeled(label, button, cx)
    }
}

/// A choice with its name before it.
fn labeled(label: &'static str, choice: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .flex_shrink_0()
        .gap(ui::size(8.))
        .body()
        .child(div().text_color(cx.look().quiet).child(label))
        .child(choice.into_any_element())
}

fn svg(chart: &Chart, title: &str, theme: &otterbase_core::chart::Theme) -> String {
    let (width, height) = FILE;
    Plot::svg(chart, title, width, height, theme)
}

/// All rows of a query, up to its first page, as columns for a chart.
async fn read(
    query: otterbase_core::Query,
    count: Option<usize>,
    cx: &mut AsyncApp,
) -> Result<ChartData, QueryError> {
    let events = query.events();
    let (mut columns, mut batches) = (Vec::new(), Vec::new());
    let mut has_more = false;
    while let Ok(event) = events.recv().await {
        match event {
            QueryEvent::Columns(new) => {
                let new = new.into_iter().take(count.unwrap_or(usize::MAX));
                columns = new.map(|column| (column.name, column.category)).collect();
                batches.clear();
            }
            QueryEvent::Rows(batch) => batches.push(batch),
            QueryEvent::Paused => {
                has_more = true;
                break;
            }
            QueryEvent::Failed(error) => return Err(error),
            _ => {}
        }
    }
    drop(query);
    let columns: Vec<(String, TypeCategory)> = columns;
    let read = async move {
        let places: Vec<_> = batches
            .iter()
            .flat_map(|batch| (0..batch.rows()).map(move |row| (batch, row)))
            .collect();
        let cell = |row: usize, column| {
            let (batch, row) = places[row];
            batch.cell(row, column)
        };
        let mut data = ChartData::read(&columns, places.len(), cell);
        data.has_more = has_more;
        data
    };
    Ok(cx.background_executor().spawn(read).await)
}

impl Focusable for ChartDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ChartDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let error = self.error.clone().map(|error| ui::banner(error, true, cx));
        let view = v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(self.controls(cx))
            .children(error);
        if self.data.is_none() {
            let can_reload = self.connection.is_some() && !self.sql.is_empty();
            return view.child(match (self.work.is_some(), can_reload) {
                (true, _) => ui::empty(
                    Scene::Dive,
                    "Reading the rows…",
                    "The chart appears as soon as they are here.",
                ),
                (false, true) => ui::empty(
                    Scene::Sleep,
                    "The rows aren’t here any more",
                    "They aren’t kept when the app closes.",
                )
                .child(
                    ui::primary_button("load", "Run the statement again")
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                ),
                (false, false) => ui::empty(
                    Scene::Sleep,
                    "The rows of this chart are gone",
                    "Draw it again from the result of a statement.",
                ),
            });
        }
        let chart = self.chart.read(cx).chart();
        // While the first one is on its way, nothing is known to be missing.
        let is_empty = chart.is_empty() && self.work.is_none();
        let notes = chart.notes.join(" ");
        view.child(div().flex_1().min_h_0().map(|this| {
            match is_empty {
                false => this
                    .px(ui::size(28.))
                    .pt(ui::size(12.))
                    .pb(ui::size(16.))
                    .child(self.chart.clone()),
                true => this.child(ui::empty(
                    Scene::Float,
                    "There is nothing to draw with these columns",
                    "Choose others above, or another kind of chart.",
                )),
            }
        }))
        .when(!notes.is_empty(), |this| {
            this.child(
                div()
                    .flex_shrink_0()
                    .px(ui::size(12.))
                    .pb(ui::size(12.))
                    .child(ui::note(ui::NoteKind::Info, notes, cx)),
            )
        })
    }
}
