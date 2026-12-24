use std::{cell::Cell, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        table::TableEvent,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Origin, QueryError, QueryEvent, Request, Rows,
    admin::{IndexHealth, IndexReport, MaintenanceTarget, MaintenanceTask, TableHealth},
    catalog::ObjectName,
    chart::Unit,
};
use uuid::Uuid;

use super::{Administration, actions::age, poll::Poll, server::Server};
use crate::{
    features::query,
    guard, shell,
    state::{State, jobs, notices},
    ui::{self, Record, RecordColumn, RecordTable, RecordTableExt as _, record_table, record_view},
};

pub struct Maintenance {
    server: Entity<Server>,
    poll: Poll,
    shows_indexes: bool,
    /// Only what something should be done about.
    is_filtered: bool,
    has_hidden: bool,
    since: Option<String>,
    counts_uses: bool,
    is_standby: bool,
    /// Every table that this user may look after.
    all: Rc<Vec<ObjectName>>,
    tables: RecordTable<TableHealth>,
    indexes: RecordTable<IndexHealth>,
    pub(super) search: Entity<InputState>,
}

fn size(bytes: Option<f64>) -> String {
    bytes.map_or_else(|| "locked".into(), |bytes| Unit::Bytes.exact(bytes))
}

fn ago(seconds: Option<f64>) -> String {
    seconds.map_or_else(|| "never".into(), |seconds| format!("{} ago", age(seconds)))
}

fn rows(number: f64) -> String {
    ui::grouped(number.max(0.) as usize)
}

/// What should be done about a table, the most useful first.
fn table_advice(table: &TableHealth) -> Vec<&'static str> {
    let advice = [
        (table.needs_vacuum(), "vacuum"),
        (table.is_bloated() && table.engine.is_empty(), "full vacuum"),
        (table.is_bloated() && !table.engine.is_empty(), "optimize"),
        (table.needs_analyze(), "analyze"),
    ];
    let wanted = advice.into_iter().filter(|(is_wanted, _)| *is_wanted);
    wanted.map(|(_, advice)| advice).collect()
}

fn index_advice(index: &IndexHealth) -> String {
    match &index.same_as {
        _ if index.is_invalid => "invalid: build it again or drop it".into(),
        Some(other) => format!("same as {other}"),
        None if index.is_unused() => "never used".into(),
        None => String::new(),
    }
}

impl Record for TableHealth {
    fn key(&self) -> u64 {
        ui::record_key((&self.name.schema, &self.name.name))
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("Table", 260., |table: &Self| table.name.to_string()),
            RecordColumn::new("Advice", 170., |table: &Self| {
                table_advice(table).join(", ")
            })
            .color(|_, cx| Some(cx.theme().warning)),
            RecordColumn::new("Engine", 90., |table: &Self| table.engine.clone()),
            RecordColumn::new("Size", 90., |table: &Self| size(table.bytes))
                .number(|table| table.bytes),
            RecordColumn::new("Indexes", 90., |table: &Self| size(table.index_bytes))
                .number(|table| table.index_bytes),
            RecordColumn::new("Rows", 100., |table: &Self| rows(table.live_rows))
                .number(|table| Some(table.live_rows)),
            RecordColumn::new("Dead rows", 100., |table: &Self| rows(table.dead_rows))
                .number(|table| Some(table.dead_rows))
                .color(|table, cx| table.needs_vacuum().then_some(cx.theme().warning)),
            RecordColumn::new("Dead", 70., |table: &Self| {
                format!("{:.0}%", table.dead_share() * 100.)
            })
            .number(|table| Some(table.dead_share())),
            RecordColumn::new("Wasted, about", 130., |table: &Self| {
                let share = table.bloat_share();
                share.zip(table.bloat_bytes).map_or_else(
                    || "unknown".into(),
                    |(share, bytes)| format!("{} ({:.0}%)", Unit::Bytes.exact(bytes), share * 100.),
                )
            })
            .number(|table| table.bloat_bytes)
            .color(|table, cx| table.is_bloated().then_some(cx.theme().warning)),
            RecordColumn::new("Changed since analyze", 160., |table: &Self| {
                rows(table.changed_rows)
            })
            .number(|table| Some(table.changed_rows)),
            RecordColumn::new("Last vacuum", 130., |table: &Self| ago(table.vacuumed))
                .number(|table| Some(table.vacuumed.unwrap_or(f64::MAX))),
            RecordColumn::new("Last analyze", 130., |table: &Self| {
                match table.hides_analyze {
                    true => "unknown".into(),
                    false => ago(table.analyzed),
                }
            })
            .number(|table| Some(table.analyzed.unwrap_or(f64::MAX))),
        ]
    }
}

impl Record for IndexHealth {
    fn key(&self) -> u64 {
        ui::record_key((&self.name.schema, &self.name.name))
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("Index", 280., |index: &Self| index.name.to_string()),
            RecordColumn::new("Table", 180., |index: &Self| index.table.clone()),
            RecordColumn::new("Advice", 240., index_advice).color(|_, cx| Some(cx.theme().warning)),
            RecordColumn::new("Size", 90., |index: &Self| {
                index
                    .bytes
                    .map_or_else(|| "unknown".into(), |bytes| Unit::Bytes.exact(bytes))
            })
            .number(|index| index.bytes),
            RecordColumn::new("Uses", 100., |index: &Self| {
                index.scans.map_or_else(|| "unknown".into(), rows)
            })
            .number(|index| index.scans),
            RecordColumn::new("Last use", 130., |index: &Self| {
                index.used.map_or_else(String::new, |used| ago(Some(used)))
            })
            .number(|index| index.used),
            RecordColumn::new("Definition", 420., |index: &Self| index.definition.clone()).code(),
        ]
    }
}

impl Maintenance {
    pub fn new(server: Entity<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&search, |this, search, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = search.read(cx).value();
                this.tables.set_text(&text, cx);
                this.indexes.set_text(&text, cx);
                cx.notify();
            }
        })
        .detach();
        let id = server.read(cx).id;
        let tables = record_table(
            move |table: &TableHealth, menu, _, cx| table_menu(id, table, menu, cx),
            window,
            cx,
        );
        let indexes = record_table(
            move |index: &IndexHealth, menu, _, cx| index_menu(id, index, menu, cx),
            window,
            cx,
        );
        tables.sort_by("Size", cx);
        tables.set_message("This database has no tables.", cx);
        indexes.sort_by("Size", cx);
        indexes.set_message("This database has no indexes.", cx);
        cx.subscribe(&tables, |_, _, _: &TableEvent, cx| cx.notify())
            .detach();
        cx.subscribe(&indexes, |_, _, _: &TableEvent, cx| cx.notify())
            .detach();
        Self {
            server,
            poll: Poll::default(),
            shows_indexes: false,
            is_filtered: false,
            has_hidden: false,
            since: None,
            counts_uses: true,
            is_standby: false,
            all: Rc::default(),
            tables,
            indexes,
            search,
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.poll.restart();
        cx.notify();
    }

    fn got(&mut self, (tables, report): (Vec<TableHealth>, IndexReport), cx: &mut Context<Self>) {
        self.has_hidden = tables.iter().any(|table| !table.can_maintain);
        self.since = report.since;
        self.is_standby = report.is_standby;
        let all = tables.iter().filter(|table| table.can_maintain);
        self.all = Rc::new(all.map(|table| table.name.clone()).collect());
        let mut hidden = Vec::new();
        if !self.server.read(cx).terms().has_dead_rows {
            hidden.extend(["Dead rows", "Dead", "Changed since analyze", "Last vacuum"]);
        }
        if tables.iter().all(|table| table.engine.is_empty()) {
            hidden.push("Engine");
        }
        if tables.iter().all(|table| table.hides_analyze) {
            hidden.push("Last analyze");
        }
        if tables.iter().all(|table| table.bloat_bytes.is_none()) {
            hidden.push("Wasted, about");
        }
        self.tables.hide(&hidden, cx);
        self.tables.set_rows(tables, cx);
        let mut hidden = Vec::new();
        if report.indexes.iter().all(|index| index.used.is_none()) {
            hidden.push("Last use");
        }
        self.counts_uses = report.indexes.iter().any(|index| index.scans.is_some());
        if !self.counts_uses {
            hidden.push("Uses");
        }
        self.indexes.hide(&hidden, cx);
        self.indexes.set_rows(report.indexes, cx);
    }

    fn filter(&mut self, is_filtered: bool, cx: &mut Context<Self>) {
        self.is_filtered = is_filtered;
        self.tables.set_filter(
            move |table| !is_filtered || !table_advice(table).is_empty(),
            cx,
        );
        self.indexes.set_filter(
            move |index| !is_filtered || !index_advice(index).is_empty(),
            cx,
        );
        cx.notify();
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = self.server.read(cx).id;
        let kinds = [("tables", "Tables", false), ("indexes", "Indexes", true)];
        type Fill = Rc<dyn Fn(PopupMenu, &App) -> PopupMenu>;
        let menu: Option<Fill> = match self.shows_indexes {
            true => self.indexes.selected(cx).cloned().map(|index| {
                Rc::new(move |menu, cx: &App| index_menu(id, &index, menu, cx)) as Fill
            }),
            false => self.tables.selected(cx).cloned().map(|table| {
                Rc::new(move |menu, cx: &App| table_menu(id, &table, menu, cx)) as Fill
            }),
        };
        let all = self.all.clone();
        let count = match self.shows_indexes {
            true => ui::count(self.indexes.count(cx), "index", "indexes"),
            false => ui::count(self.tables.count(cx), "table", "tables"),
        };
        h_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .children(kinds.map(|(name, label, indexes)| {
                Button::new(name)
                    .label(label)
                    .small()
                    .ghost()
                    .selected(self.shows_indexes == indexes)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.shows_indexes = indexes;
                        cx.notify();
                    }))
            }))
            .child(
                div().w(px(240.)).child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .aria_label("Filter tables and indexes"),
                ),
            )
            .child(
                Button::new("advice")
                    .label("Only with advice")
                    .small()
                    .ghost()
                    .selected(self.is_filtered)
                    .on_click(cx.listener(|this, _, _, cx| this.filter(!this.is_filtered, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(count),
            )
            .child(
                Button::new("actions")
                    .label("Selected")
                    .small()
                    .outline()
                    .dropdown_caret(true)
                    .disabled(menu.is_none())
                    .dropdown_menu(move |popup, _, cx| match &menu {
                        Some(menu) => menu(popup, cx),
                        None => popup,
                    }),
            )
            .child(
                Button::new("everything")
                    .label("Whole database")
                    .small()
                    .outline()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, cx| {
                        let by_name = MaintenanceTarget::Tables(all.to_vec());
                        for (label, task) in EVERYTHING {
                            // Some servers want to hear the name of each table.
                            for target in [None, Some(by_name.clone())] {
                                if statement(id, &task, target.as_ref(), cx).is_some() {
                                    menu = menu.item(action(id, label, task, target));
                                    break;
                                }
                            }
                        }
                        menu
                    }),
            )
    }
}

pub const VACUUM: MaintenanceTask = MaintenanceTask::Vacuum {
    full: false,
    analyze: true,
    freeze: false,
};

/// What can be done with all tables at once.
const EVERYTHING: [(&str, MaintenanceTask); 5] = [
    ("Vacuum…", VACUUM),
    ("Analyze…", MaintenanceTask::Analyze),
    ("Optimize…", MaintenanceTask::Optimize),
    (
        "Rebuild indexes…",
        MaintenanceTask::Reindex {
            concurrently: false,
        },
    ),
    ("Check…", CHECK),
];

pub const CHECK: MaintenanceTask = MaintenanceTask::Check { extended: false };

fn action(
    connection: Uuid,
    label: &'static str,
    task: MaintenanceTask,
    target: Option<MaintenanceTarget>,
) -> PopupMenuItem {
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        ask(connection, task.clone(), target.clone(), window, cx);
    })
}

fn table_menu(id: Uuid, table: &TableHealth, mut menu: PopupMenu, cx: &App) -> PopupMenu {
    let target = Some(MaintenanceTarget::Table(table.name.clone()));
    let refresh = MaintenanceTask::Refresh {
        concurrently: table.has_unique_index,
    };
    let reindex = MaintenanceTask::Reindex { concurrently: true };
    let cluster = MaintenanceTask::Cluster {
        index: table.clustered_on.clone(),
    };
    let tasks = [
        ("Refresh…", refresh, table.is_materialized_view),
        ("Vacuum…", VACUUM, true),
        ("Analyze…", MaintenanceTask::Analyze, true),
        ("Rebuild indexes…", reindex, true),
        ("Cluster…", cluster, true),
        ("Optimize…", MaintenanceTask::Optimize, true),
        ("Check…", CHECK, true),
        ("Repair…", MaintenanceTask::Repair, table.can_repair),
    ];
    for (label, task, fits) in tasks {
        if fits && statement(id, &task, target.as_ref(), cx).is_some() {
            let item = action(id, label, task, target.clone());
            menu = menu.item(item.disabled(!table.can_maintain));
        }
    }
    menu
}

fn index_menu(id: Uuid, index: &IndexHealth, mut menu: PopupMenu, cx: &App) -> PopupMenu {
    let target = MaintenanceTarget::Index(index.name.clone());
    let table = ObjectName::new(index.name.schema.clone(), index.table.clone());
    let cluster = MaintenanceTask::Cluster {
        index: Some(index.name.name.clone()),
    };
    let rebuild = MaintenanceTask::Reindex { concurrently: true };
    let table = MaintenanceTarget::Table(table);
    if statement(id, &rebuild, Some(&target), cx).is_some() {
        let item = action(id, "Rebuild…", rebuild, Some(target));
        menu = menu.item(item.disabled(!index.can_maintain));
    }
    if statement(id, &cluster, Some(&table), cx).is_some() {
        let item = action(id, "Order the table by it…", cluster, Some(table));
        menu = menu
            .item(item.disabled(!index.can_maintain || index.is_invalid))
            .separator();
    }
    let connections = State::global(cx).connections.read(cx);
    let admin = connections
        .connection(id)
        .and_then(|connection| connection.driver().administration());
    let sql = admin.and_then(|admin| admin.drop_index(index));
    let can_drop = sql.is_some();
    let sql = sql.map_or_else(String::new, |sql| format!("{sql};"));
    menu.item(
        PopupMenuItem::new("Write DROP INDEX in editor")
            .disabled(!can_drop)
            .on_click(move |_, window, cx| {
                query::open(&sql, Some(id), window, cx);
            }),
    )
}

/// Lets the user pick the options, shows the statement, and starts it.
pub fn ask(
    connection: Uuid,
    task: MaintenanceTask,
    target: Option<MaintenanceTarget>,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|_| Options {
        connection,
        task,
        target,
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let options = form.read(cx);
        let title = match &options.target {
            Some(target) if let Some(name) = target.name() => {
                format!("{} {name}", options.task.title())
            }
            _ => format!("{} the whole database", options.task.title()),
        };
        let started = form.clone();
        dialog
            .title(title)
            .w(px(520.))
            .child(form.clone())
            .footer(ui::dialog_footer("Start"))
            .on_ok(move |_, _, cx| {
                let options = started.read(cx);
                let (id, task) = (options.connection, options.task.clone());
                start(id, task, options.target.clone(), cx);
                true
            })
    });
    ui::hold_focus(window, cx);
}

struct Options {
    connection: Uuid,
    task: MaintenanceTask,
    target: Option<MaintenanceTarget>,
}

pub fn statement(
    connection: Uuid,
    task: &MaintenanceTask,
    target: Option<&MaintenanceTarget>,
    cx: &App,
) -> Option<String> {
    let connections = State::global(cx).connections.read(cx);
    let connection = connections.connection(connection)?;
    let admin = connection.driver().administration()?;
    admin.maintenance(connection.server(), task, target)
}

impl Render for Options {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        type Change = fn(&mut MaintenanceTask, bool);
        let options: Vec<(&'static str, &'static str, bool, Change)> = match &self.task {
            MaintenanceTask::Vacuum {
                full,
                analyze,
                freeze,
            } => vec![
                (
                    "analyze",
                    "Also collect statistics for the planner",
                    *analyze,
                    |task, on| {
                        if let MaintenanceTask::Vacuum { analyze, .. } = task {
                            *analyze = on;
                        }
                    },
                ),
                (
                    "freeze",
                    "Freeze all rows, so that later vacuums can skip them",
                    *freeze,
                    |task, on| {
                        if let MaintenanceTask::Vacuum { freeze, .. } = task {
                            *freeze = on;
                        }
                    },
                ),
                (
                    "full",
                    "Give free space back to the disk (full)",
                    *full,
                    |task, on| {
                        if let MaintenanceTask::Vacuum { full, .. } = task {
                            *full = on;
                        }
                    },
                ),
            ],
            MaintenanceTask::Reindex { concurrently }
            | MaintenanceTask::Refresh { concurrently } => vec![(
                "concurrently",
                "Let others go on meanwhile, which takes longer",
                *concurrently,
                |task, on| {
                    if let MaintenanceTask::Reindex { concurrently }
                    | MaintenanceTask::Refresh { concurrently } = task
                    {
                        *concurrently = on;
                    }
                },
            )],
            MaintenanceTask::Check { extended } => vec![(
                "extended",
                "Also compare every row with every index, which takes much longer",
                *extended,
                |task, on| {
                    if let MaintenanceTask::Check { extended } = task {
                        *extended = on;
                    }
                },
            )],
            MaintenanceTask::Analyze
            | MaintenanceTask::Cluster { .. }
            | MaintenanceTask::Optimize
            | MaintenanceTask::Repair => Vec::new(),
        };
        // Not every server knows all of them.
        let options = options.into_iter().filter(|(_, _, is_on, change)| {
            let with = |on| {
                let mut task = self.task.clone();
                change(&mut task, on);
                statement(self.connection, &task, self.target.as_ref(), cx)
            };
            with(*is_on) != with(!is_on)
        });
        let options: Vec<_> = options.collect();
        let theme = cx.theme();
        let sql = statement(self.connection, &self.task, self.target.as_ref(), cx);
        let connections = State::global(cx).connections.read(cx);
        let admin = connections.connection(self.connection);
        let admin = admin.and_then(|open| open.driver().administration());
        let blocks = admin.and_then(|admin| admin.maintenance_blocks(&self.task));
        v_flex()
            .gap_3()
            .children(options.into_iter().map(|(id, label, is_on, change)| {
                ui::checkbox(id, label).checked(is_on).on_click(cx.listener(
                    move |this, on: &bool, _, cx| {
                        change(&mut this.task, *on);
                        cx.notify();
                    },
                ))
            }))
            .children(blocks.map(|text| {
                div()
                    .p_2()
                    .rounded(theme.radius)
                    .bg(theme.warning.opacity(0.12))
                    .text_sm()
                    .child(text)
            }))
            .children(sql.map(|sql| ui::code_block(sql.into(), cx)))
    }
}

/// What a task has changed shows up in the lists.
fn read_again(id: Uuid, cx: &mut App) {
    for tab in shell::all::<Administration>(cx) {
        if tab.read(cx).connection_id(cx) == id {
            let list = tab.read(cx).maintenance.clone();
            list.update(cx, Maintenance::refresh);
        }
    }
}

/// Runs it as a job, on a session of its own.
fn start(id: Uuid, task: MaintenanceTask, target: Option<MaintenanceTarget>, cx: &mut App) {
    let connections = State::global(cx).connections.read(cx);
    let connection = connections.connection(id).cloned();
    let sql = statement(id, &task, target.as_ref(), cx);
    let (Some(connection), Some(sql)) = (connection, sql) else {
        return notices::error(task.title(), "The connection was closed.", cx);
    };
    let name = target.as_ref().and_then(MaintenanceTarget::name);
    let name = name.map(ToString::to_string);
    let title = match &name {
        Some(name) => format!("{} {name}", task.title()),
        None => format!("{} {}", task.title(), connection.profile().name),
    };
    let allowed = guard::allows(id, &sql, cx);
    cx.spawn(async move |cx| {
        if !allowed.await {
            return;
        }
        let done = title.clone();
        cx.update(|cx| {
            let job = jobs::start(title, cx, async move |job, cx| {
                job.report(None, "starting", cx);
                let open = || async {
                    let closed = || QueryError::new("The connection was closed.");
                    let session = connection.open_session().recv().await;
                    let session = session.map_err(|_| closed())?;
                    session.map_err(|error| QueryError::new(error.message))
                };
                let worker = open().await?;
                let watcher = open().await?;
                let Some(admin) = connection.driver().administration() else {
                    return Ok(());
                };
                let number = admin.session_id(&worker).await?;
                let is_over = Rc::new(Cell::new(false));
                let watched = is_over.clone();
                let watch = cx.spawn(async move |cx| {
                    while !watched.get() {
                        // Not every kind of task has one, and that is fine.
                        if let Ok(Some(progress)) = admin.progress(&watcher, number).await
                            && !watched.get()
                        {
                            job.report(progress.done, progress.phase, cx);
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                    }
                });
                // Dropping it cancels it on the server.
                let query = worker.run(Request {
                    sql,
                    origin: Origin::User,
                    page: 100,
                    begin: None,
                });
                let events = query.events();
                let mut problem = None;
                let mut warnings = Vec::new();
                let mut answers = Vec::new();
                while let Ok(event) = events.recv().await {
                    match event {
                        QueryEvent::Failed(error) => problem = Some(error),
                        QueryEvent::Notice(notice) => warnings.push(notice.message),
                        QueryEvent::Columns(columns) => answers.push(Rows::new(columns)),
                        QueryEvent::Rows(batch) => {
                            if let Some(answer) = answers.last_mut() {
                                answer.push(batch);
                            }
                        }
                        QueryEvent::Paused => query.fetch_more(),
                        _ => {}
                    }
                }
                is_over.set(true);
                drop(watch);
                if let Some(error) = problem {
                    return Err(error);
                }
                let mut problems = Vec::new();
                for answer in &answers {
                    let report = admin.maintenance_report(answer);
                    problems.extend(report.problems);
                    warnings.extend(report.notes);
                }
                if !problems.is_empty() {
                    return Err(QueryError::new(problems.join("\n")));
                }
                cx.update(|cx| {
                    // Such as tables that were skipped.
                    notices::info(format!("{done} is done"), warnings.join("\n"), cx);
                    read_again(id, cx);
                });
                Ok::<_, QueryError>(())
            });
            jobs::ask_before_quitting(job, cx);
        });
    })
    .detach();
}

impl Render for Maintenance {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let server = self.server.clone();
        self.poll.look(
            &server,
            None,
            |this: &mut Self| &mut this.poll,
            async |link| {
                let tables = link.admin.table_health(&link.session).await?;
                let indexes = link.admin.index_health(&link.session).await?;
                Ok((tables, indexes))
            },
            Self::got,
            cx,
        );
        let terms = self.server.read(cx).terms();
        let standby = "This is a standby, which counts its own uses of an index only. It may be \
                       in use on the other servers.";
        let since = self.since.as_ref().map_or_else(
            || "Uses of indexes were never reset. ".to_owned(),
            |since| format!("Uses of indexes are counted since {since}. "),
        );
        let note = match self.shows_indexes {
            true if !self.counts_uses => terms.indexes_note.to_owned(),
            true => {
                since
                    + terms.indexes_note
                    + "Before dropping an unused one, think of monthly reports and of replicas."
            }
            false => terms.tables_note.to_owned(),
        };
        let has_read = self.poll.has_read();
        v_flex()
            .size_full()
            .children(
                self.poll
                    .error
                    .clone()
                    .map(|error| ui::banner(error, true, cx)),
            )
            .when(self.is_standby && self.shows_indexes, |this| {
                this.child(ui::banner(standby, false, cx))
            })
            .when(self.has_hidden, |this| {
                this.child(ui::banner(terms.not_maintainable, false, cx))
            })
            .child(self.toolbar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .when(has_read, |this| match self.shows_indexes {
                        true => this.child(record_view(&self.indexes, "Indexes")),
                        false => this.child(record_view(&self.tables, "Tables")),
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(note),
            )
    }
}
