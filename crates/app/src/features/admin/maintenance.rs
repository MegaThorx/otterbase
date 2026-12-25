use std::{cell::Cell, collections::HashSet, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        checkbox::Checkbox,
        h_flex,
        input::{InputEvent, InputState},
        menu::PopupMenu,
        table::TableEvent,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Connection, Origin, QueryError, QueryEvent, Request, Rows,
    admin::{IndexHealth, IndexReport, MaintenanceTarget, MaintenanceTask, TableHealth},
    catalog::ObjectName,
    chart::Unit,
};
use uuid::Uuid;

use super::{Administration, actions::age, poll::Poll, server::Server};
use crate::{
    features::{query, sizes},
    guard, shell,
    state::{State, jobs, notices},
    ui::{
        self, ActiveLook as _, Letters as _, NoteKind, Record, RecordColumn, RecordTable,
        RecordTableExt as _, Scene, menus::Entry, record_table, record_view, size,
    },
};

pub struct Maintenance {
    server: Entity<Server>,
    poll: Poll,
    kind: Kind,
    /// Only what something should be done about.
    is_filtered: bool,
    has_hidden: bool,
    since: Option<String>,
    counts_uses: bool,
    is_standby: bool,
    /// Every table that this user may look after.
    all: Rc<Vec<ObjectName>>,
    schemas: Vec<String>,
    health: Vec<TableHealth>,
    /// The tables with a check, by their keys.
    picked: HashSet<u64>,
    tables: RecordTable<TableRow>,
    indexes: RecordTable<IndexHealth>,
    pub(super) search: Entity<InputState>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tables,
    Indexes,
    Sizes,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Tables, Self::Indexes, Self::Sizes];

    fn title(self) -> &'static str {
        match self {
            Self::Tables => "Tables",
            Self::Indexes => "Indexes",
            Self::Sizes => "Sizes",
        }
    }
}

/// A table with its check box.
struct TableRow {
    health: TableHealth,
    is_picked: bool,
    page: WeakEntity<Maintenance>,
}

fn stored(bytes: Option<f64>) -> String {
    bytes.map_or_else(|| "locked".into(), |bytes| Unit::Bytes.exact(bytes))
}

fn ago(seconds: Option<f64>) -> String {
    seconds.map_or_else(|| "never".into(), |seconds| format!("{} ago", age(seconds)))
}

fn rows(number: f64) -> String {
    ui::grouped(number.max(0.) as usize)
}

/// What should be done about a table, the most useful first.
fn table_advice(table: &TableHealth) -> Vec<String> {
    let dead = table.dead_share() * 100.;
    let wasted = table.bloat_share().unwrap_or_default() * 100.;
    let advice = [
        (
            table.needs_vacuum(),
            format!("Vacuum it, {dead:.0}% is dead"),
        ),
        (
            table.is_bloated() && table.engine.is_empty(),
            format!("Full vacuum, {wasted:.0}% is wasted"),
        ),
        (
            table.is_bloated() && !table.engine.is_empty(),
            format!("Optimize it, {wasted:.0}% is wasted"),
        ),
        (
            table.needs_analyze(),
            match table.analyzed {
                None if !table.hides_analyze => "Analyze it, never done".into(),
                _ => "Analyze it, much has changed".into(),
            },
        ),
    ];
    let wanted = advice.into_iter().filter(|(is_wanted, _)| *is_wanted);
    wanted.map(|(_, advice)| advice).collect()
}

fn index_advice(index: &IndexHealth) -> String {
    match &index.same_as {
        _ if index.is_invalid => "Invalid: build it again or drop it".into(),
        Some(other) => format!("Same as {other}"),
        None if index.is_unused() => "Never used".into(),
        None => String::new(),
    }
}

impl Record for TableRow {
    fn key(&self) -> u64 {
        ui::record_key((&self.health.name.schema, &self.health.name.name))
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("", 44., |_: &Self| String::new())
                .number(|row| Some(f64::from(u8::from(row.is_picked))))
                .draw(|row, _| {
                    let (key, page) = (row.key(), row.page.clone());
                    let name = format!("Choose {}", row.health.name);
                    h_flex()
                        .size_full()
                        .child(
                            Checkbox::new(("pick", key))
                                .accessibility_label(name)
                                .checked(row.is_picked)
                                .on_click(move |on: &bool, _, cx| {
                                    let _ = page.update(cx, |page, cx| page.pick(key, *on, cx));
                                }),
                        )
                        .into_any_element()
                }),
            RecordColumn::new("Table", 230., |row: &Self| row.health.name.to_string()),
            RecordColumn::new("Engine", 90., |row: &Self| row.health.engine.clone()),
            RecordColumn::new("Size", 90., |row: &Self| stored(row.health.bytes))
                .number(|row| row.health.bytes),
            RecordColumn::new("Rows", 100., |row: &Self| rows(row.health.live_rows))
                .number(|row| Some(row.health.live_rows)),
            RecordColumn::new("Dead rows", 100., |row: &Self| rows(row.health.dead_rows))
                .number(|row| Some(row.health.dead_rows))
                .color(|row, cx| row.health.needs_vacuum().then_some(cx.look().warning)),
            RecordColumn::new("Last vacuum", 130., |row: &Self| ago(row.health.vacuumed))
                .number(|row| Some(row.health.vacuumed.unwrap_or(f64::MAX))),
            RecordColumn::new("Last analyze", 130., |row: &Self| {
                match row.health.hides_analyze {
                    true => "unknown".into(),
                    false => ago(row.health.analyzed),
                }
            })
            .number(|row| Some(row.health.analyzed.unwrap_or(f64::MAX))),
            RecordColumn::new("Advice", 240., |row: &Self| {
                table_advice(&row.health).join(" · ")
            })
            .color(|_, cx| Some(cx.look().warning)),
            RecordColumn::new("Dead", 70., |row: &Self| {
                format!("{:.0}%", row.health.dead_share() * 100.)
            })
            .number(|row| Some(row.health.dead_share())),
            RecordColumn::new("Wasted, about", 130., |row: &Self| {
                let share = row.health.bloat_share();
                share.zip(row.health.bloat_bytes).map_or_else(
                    || "unknown".into(),
                    |(share, bytes)| format!("{} ({:.0}%)", Unit::Bytes.exact(bytes), share * 100.),
                )
            })
            .number(|row| row.health.bloat_bytes)
            .color(|row, cx| row.health.is_bloated().then_some(cx.look().warning)),
            RecordColumn::new("Changed since analyze", 160., |row: &Self| {
                rows(row.health.changed_rows)
            })
            .number(|row| Some(row.health.changed_rows)),
            RecordColumn::new("Indexes", 90., |row: &Self| stored(row.health.index_bytes))
                .number(|row| row.health.index_bytes),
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
            RecordColumn::new("Advice", 240., index_advice).color(|_, cx| Some(cx.look().warning)),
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
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter tables and indexes"));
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
            move |row: &TableRow, menu, window, cx| {
                let actions = table_actions(id, &row.health, cx);
                fill(menu, actions, window, cx)
            },
            window,
            cx,
        );
        let indexes = record_table(
            move |index: &IndexHealth, menu, window, cx| {
                let actions = index_actions(id, index, cx);
                fill(menu, actions, window, cx)
            },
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
            kind: Kind::Tables,
            is_filtered: false,
            has_hidden: false,
            since: None,
            counts_uses: true,
            is_standby: false,
            all: Rc::default(),
            schemas: Vec::new(),
            health: Vec::new(),
            picked: HashSet::new(),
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
        let schemas = tables.iter().map(|table| table.name.schema.clone());
        self.schemas = schemas.collect();
        self.schemas.sort_unstable();
        self.schemas.dedup();
        self.health = tables;
        self.fill(cx);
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

    fn fill(&mut self, cx: &mut Context<Self>) {
        let page = cx.weak_entity();
        let rows = self.health.iter().map(|health| {
            let mut row = TableRow {
                health: health.clone(),
                is_picked: false,
                page: page.clone(),
            };
            row.is_picked = self.picked.contains(&row.key());
            row
        });
        let rows: Vec<_> = rows.collect();
        // Those that are gone aren't chosen anymore.
        self.picked = rows
            .iter()
            .filter(|row| row.is_picked)
            .map(Record::key)
            .collect();
        self.tables.set_rows(rows, cx);
    }

    pub(super) fn pick(&mut self, key: u64, is_picked: bool, cx: &mut Context<Self>) {
        match is_picked {
            true => self.picked.insert(key),
            false => self.picked.remove(&key),
        };
        self.fill(cx);
        cx.notify();
    }

    /// What the buttons are about: the tables with a check, else the one that
    /// is selected. Empty for the whole database.
    fn chosen(&self, cx: &App) -> Vec<TableHealth> {
        if self.picked.is_empty() {
            let selected = self.tables.selected(cx);
            return selected.map(|row| row.health.clone()).into_iter().collect();
        }
        let is_picked = |table: &&TableHealth| {
            let key = ui::record_key((&table.name.schema, &table.name.name));
            self.picked.contains(&key)
        };
        self.health.iter().filter(is_picked).cloned().collect()
    }

    fn filter(&mut self, is_filtered: bool, cx: &mut Context<Self>) {
        self.is_filtered = is_filtered;
        self.tables.set_filter(
            move |row| !is_filtered || !table_advice(&row.health).is_empty(),
            cx,
        );
        self.indexes.set_filter(
            move |index| !is_filtered || !index_advice(index).is_empty(),
            cx,
        );
        cx.notify();
    }

    /// What can be done, the most important first.
    fn actions(&self, cx: &App) -> Vec<Action> {
        let id = self.server.read(cx).id;
        if self.kind == Kind::Indexes {
            let selected = self.indexes.selected(cx);
            return selected.map_or_else(Vec::new, |index| index_actions(id, index, cx));
        }
        let chosen = self.chosen(cx);
        match chosen.as_slice() {
            [] => everything(id, &self.all, cx),
            [table] => table_actions(id, table, cx),
            tables => {
                let names = tables.iter().filter(|table| table.can_maintain);
                let names: Vec<_> = names.map(|table| table.name.clone()).collect();
                let target = MaintenanceTarget::Tables(names);
                let tasks = EVERYTHING
                    .into_iter()
                    .filter(|(_, task)| !statements(id, task, Some(&target), cx).is_empty());
                tasks
                    .map(|(label, task)| action(id, label, task, Some(target.clone())))
                    .collect()
            }
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = self.server.read(cx).id;
        let kind = self.kind;
        let this = cx.weak_entity();
        let bar = ui::bar().child(ui::segments(
            "maintenance-view",
            Kind::ALL.map(Kind::title),
            Kind::ALL.iter().position(|other| *other == kind),
            move |ix, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.kind = Kind::ALL[ix];
                    cx.notify();
                });
            },
        ));
        if kind == Kind::Sizes {
            return bar;
        }
        let count = match kind {
            Kind::Indexes => ui::count(self.indexes.count(cx), "index", "indexes"),
            _ if !self.picked.is_empty() => format!("{} chosen", ui::grouped(self.picked.len())),
            _ => ui::count(self.tables.count(cx), "table", "tables"),
        };
        let mut actions = self.actions(cx).into_iter();
        let mut more: Vec<Entry> = Vec::new();
        let mut buttons = Vec::new();
        for (id, action) in ["first", "second"].into_iter().zip(actions.by_ref()) {
            let button = match id {
                "first" => ui::primary_button(id, action.label),
                _ => ui::plain_button(id, action.label),
            };
            buttons.push(button.on_click(move |_, window, cx| (action.run)(window, cx)));
        }
        more.extend(actions.map(Action::entry));
        let is_whole = kind == Kind::Tables && self.chosen(cx).is_empty();
        let all = self.all.clone();
        bar.child(
            div()
                .w(size(240.))
                .min_w(size(100.))
                .child(ui::search_field(&self.search, cx).aria_label("Filter tables and indexes")),
        )
        .child(
            ui::checkbox("advice", "Only with advice")
                .checked(self.is_filtered)
                .on_click(cx.listener(|this, on: &bool, _, cx| this.filter(*on, cx))),
        )
        .child(ui::gap())
        .child(
            div()
                .flex_shrink_0()
                .mx(size(6.))
                .body()
                .text_color(cx.look().quiet)
                .child(count),
        )
        .children(buttons)
        .child(ui::menus::more_button(
            "maintenance-more",
            move |_, _| {
                let mut entries = more.clone();
                if !is_whole {
                    let all = all.clone();
                    entries.push(Entry::list(
                        "Whole database",
                        "whole",
                        move |menu, window, cx| {
                            let actions = everything(id, &all, cx);
                            fill(menu, actions, window, cx)
                        },
                    ));
                }
                entries
            },
            cx,
        ))
    }

    /// The place of the sizes. Once `features/sizes.rs` can be put into
    /// another page, its view belongs here instead of the buttons that open
    /// its own tab.
    fn sizes(&self, cx: &App) -> AnyElement {
        let id = self.server.read(cx).id;
        let schemas = self.schemas.iter().take(12).cloned().enumerate();
        ui::empty(
            Scene::Float,
            "Where the space goes",
            match self.schemas.is_empty() {
                true => "This database has no tables.",
                false => "See how large the tables and indexes of a schema are.",
            },
        )
        .children(schemas.map(|(ix, schema)| {
            ui::plain_button(("schema", ix), schema.clone())
                .on_click(move |_, window, cx| sizes::open(id, &schema, window, cx))
        }))
        .into_any_element()
    }
}

type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// Something to do, on a button or in a menu.
#[derive(Clone)]
struct Action {
    label: &'static str,
    group: &'static str,
    run: Run,
}

impl Action {
    fn new(
        label: &'static str,
        group: &'static str,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label,
            group,
            run: Rc::new(run),
        }
    }

    fn entry(self) -> Entry {
        Entry::new(self.label, self.group, move |window, cx| {
            (self.run)(window, cx);
        })
    }
}

fn fill(menu: PopupMenu, actions: Vec<Action>, window: &mut Window, cx: &mut App) -> PopupMenu {
    let entries = actions.into_iter().map(Action::entry).collect();
    ui::menus::fill(menu, entries, window, cx)
}

/// What can be done with the whole database.
fn everything(id: Uuid, all: &[ObjectName], cx: &App) -> Vec<Action> {
    let by_name = MaintenanceTarget::Tables(all.to_vec());
    let mut entries = Vec::new();
    for (label, task) in EVERYTHING {
        // Some servers want to hear the name of each table.
        for target in [None, Some(by_name.clone())] {
            if statement(id, &task, target.as_ref(), cx).is_some() {
                entries.push(Action::new(label, "", move |window, cx| {
                    let what = "the whole database".to_owned();
                    ask_about(id, task.clone(), target.clone(), what, window, cx);
                }));
                break;
            }
        }
    }
    entries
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
) -> Action {
    Action::new(label, "", move |window, cx| {
        ask(connection, task.clone(), target.clone(), window, cx);
    })
}

fn copy_name(name: &ObjectName) -> Action {
    let name = name.to_string();
    Action::new("Copy name", "name", move |_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
    })
}

fn table_actions(id: Uuid, table: &TableHealth, cx: &App) -> Vec<Action> {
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
    let mut entries = Vec::new();
    for (label, task, fits) in tasks {
        if fits && table.can_maintain && statement(id, &task, target.as_ref(), cx).is_some() {
            entries.push(action(id, label, task, target.clone()));
        }
    }
    entries.push(copy_name(&table.name));
    entries
}

fn index_actions(id: Uuid, index: &IndexHealth, cx: &App) -> Vec<Action> {
    let target = MaintenanceTarget::Index(index.name.clone());
    let table = ObjectName::new(index.name.schema.clone(), index.table.clone());
    let cluster = MaintenanceTask::Cluster {
        index: Some(index.name.name.clone()),
    };
    let rebuild = MaintenanceTask::Reindex { concurrently: true };
    let table = MaintenanceTarget::Table(table);
    let mut entries = Vec::new();
    if index.can_maintain && statement(id, &rebuild, Some(&target), cx).is_some() {
        entries.push(action(id, "Rebuild…", rebuild, Some(target)));
    }
    if index.can_maintain
        && !index.is_invalid
        && statement(id, &cluster, Some(&table), cx).is_some()
    {
        entries.push(action(id, "Order the table by it…", cluster, Some(table)));
    }
    let connections = State::global(cx).connections.read(cx);
    let admin = connections
        .connection(id)
        .and_then(|connection| connection.driver().administration());
    if let Some(sql) = admin.and_then(|admin| admin.drop_index(index)) {
        let sql = format!("{sql};");
        entries.push(Action::new(
            "Write DROP INDEX in editor",
            "drop",
            move |window, cx| {
                query::open(&sql, Some(id), window, cx);
            },
        ));
    }
    entries.push(copy_name(&index.name));
    entries
}

/// Lets the user pick the options, shows the statement, and starts it.
pub fn ask(
    connection: Uuid,
    task: MaintenanceTask,
    target: Option<MaintenanceTarget>,
    window: &mut Window,
    cx: &mut App,
) {
    let what = match &target {
        Some(MaintenanceTarget::Table(name) | MaintenanceTarget::Index(name)) => name.to_string(),
        Some(MaintenanceTarget::Tables(names)) => ui::count(names.len(), "table", "tables"),
        None => "the whole database".into(),
    };
    ask_about(connection, task, target, what, window, cx);
}

fn ask_about(
    connection: Uuid,
    task: MaintenanceTask,
    target: Option<MaintenanceTarget>,
    what: String,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|_| Options {
        connection,
        task,
        target,
        what,
    });
    ui::open_dialog(window, cx, move |dialog, window, cx| {
        let options = form.read(cx);
        let task = options.task.title();
        let title = format!("{task} {}", options.what);
        let started = form.clone();
        dialog
            .title(title)
            .w(size(480.).to_pixels(window.rem_size()))
            .child(form.clone())
            .footer(ui::dialog_footer(task))
            .on_ok(move |_, _, cx| {
                started.update(cx, |options, cx| options.start(cx));
                true
            })
    });
    ui::hold_focus(window, cx);
}

struct Options {
    connection: Uuid,
    task: MaintenanceTask,
    target: Option<MaintenanceTarget>,
    /// Such as the name of the table.
    what: String,
}

/// Several tables need a statement each where the server takes only one.
pub(super) fn statements(
    connection: Uuid,
    task: &MaintenanceTask,
    target: Option<&MaintenanceTarget>,
    cx: &App,
) -> Vec<String> {
    if let Some(sql) = statement(connection, task, target, cx) {
        return vec![sql];
    }
    let Some(MaintenanceTarget::Tables(names)) = target else {
        return Vec::new();
    };
    let targets = names.iter().cloned().map(MaintenanceTarget::Table);
    let each = targets.map(|target| statement(connection, task, Some(&target), cx));
    each.collect::<Option<_>>().unwrap_or_default()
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
                statements(self.connection, &task, self.target.as_ref(), cx)
            };
            with(*is_on) != with(!is_on)
        });
        let options: Vec<_> = options.collect();
        let sql = statements(self.connection, &self.task, self.target.as_ref(), cx);
        let connections = State::global(cx).connections.read(cx);
        let admin = connections.connection(self.connection);
        let admin = admin.and_then(|open| open.driver().administration());
        let blocks = admin.and_then(|admin| admin.maintenance_blocks(&self.task));
        v_flex()
            .gap(size(12.))
            .children(options.into_iter().map(|(id, label, is_on, change)| {
                ui::checkbox(id, label).checked(is_on).on_click(cx.listener(
                    move |this, on: &bool, _, cx| {
                        change(&mut this.task, *on);
                        cx.notify();
                    },
                ))
            }))
            .child(match blocks {
                Some(text) => ui::note(NoteKind::Warning, text, cx),
                None => ui::note(NoteKind::Info, "Others can go on working meanwhile.", cx),
            })
            .when(!sql.is_empty(), |this| {
                this.child(ui::code_block(sql.join(";\n").into(), cx))
            })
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

impl Options {
    /// Runs it as a job, on a session of its own.
    fn start(&self, cx: &mut App) {
        let id = self.connection;
        let connections = State::global(cx).connections.read(cx);
        let connection = connections.connection(id).cloned();
        let sql = statements(id, &self.task, self.target.as_ref(), cx);
        let Some(connection) = connection.filter(|_| !sql.is_empty()) else {
            return notices::error(self.task.title(), "The connection was closed.", cx);
        };
        let is_whole = !matches!(
            self.target,
            Some(MaintenanceTarget::Table(_) | MaintenanceTarget::Index(_))
        ) && self.what.starts_with("the ");
        let title = match is_whole {
            true => format!("{} {}", self.task.title(), connection.profile().name),
            false => format!("{} {}", self.task.title(), self.what),
        };
        start(connection, title, sql, cx);
    }
}

fn start(connection: Connection, title: String, statements: Vec<String>, cx: &mut App) {
    let id = connection.profile().id;
    let allowed = guard::allows(id, &statements.join(";\n"), cx);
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
                let mut problem = None;
                let mut warnings = Vec::new();
                let mut answers = Vec::new();
                for sql in statements {
                    // Dropping it cancels it on the server.
                    let query = worker.run(Request {
                        sql,
                        origin: Origin::User,
                        page: 100,
                        begin: None,
                    });
                    let events = query.events();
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
                    if problem.is_some() {
                        break;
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
        let shows_indexes = self.kind == Kind::Indexes;
        let note = match shows_indexes {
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
            .when(self.is_standby && shows_indexes, |this| {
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
                    .when(has_read, |this| match self.kind {
                        Kind::Tables => this.child(record_view(&self.tables, "Tables")),
                        Kind::Indexes => this.child(record_view(&self.indexes, "Indexes")),
                        Kind::Sizes => this.child(self.sizes(cx)),
                    }),
            )
            .when(self.kind != Kind::Sizes, |this| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .px(size(16.))
                        .py(size(8.))
                        .small_text()
                        .text_color(cx.look().quiet)
                        .child(note),
                )
            })
    }
}
