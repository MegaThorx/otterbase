//! How much space the tables and indexes of a schema take up, or those of a
//! whole database.

mod pebbles;

use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        Sizable as _,
        table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState},
        tooltip::Tooltip,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::{
    Introspect, ObjectKind, ObjectName, ObjectRef, RelationKind, RelationSize,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    features::object::{self, Page},
    registry::{Document, DocumentEvent, Registry, Saved, TreeAction, TreeNode},
    shell,
    state::{State, connections::ConnectionsEvent},
    ui::{self, ActiveLook as _, Letters as _, Scene, bytes, grouped, menus::Entry, size},
};

pub fn register(registry: &mut Registry) {
    registry.document::<Sizes>();
    registry.tree_action(TreeAction::new(
        "Table and index sizes",
        "3 show",
        |node, _| matches!(node, TreeNode::Object { object, .. } if object.kind == ObjectKind::Schema),
        |node, window, cx| {
            if let TreeNode::Object { connection, object } = node {
                open(*connection, &object.name.schema, window, cx);
            }
        },
    ));
}

pub fn open(connection: Uuid, schema: &str, window: &mut Window, cx: &mut App) {
    let known = shell::find::<Sizes>(cx, |tab| {
        tab.connection == Some(connection) && tab.kept.schema == schema
    });
    if let Some(tab) = known {
        return shell::show(&tab, window, cx);
    }
    let kept = Kept {
        schema: schema.to_owned(),
        ..Kept::default()
    };
    let saved = Saved {
        connection: Some(connection),
        state: serde_json::to_value(kept).unwrap_or_default(),
        text: String::new(),
    };
    shell::open::<Sizes>(saved, window, cx);
}

/// The sizes of all schemas, as a part of another page. It has no bar of its
/// own kind of page around it, but a line with its title and how it is shown.
/// [`Sizes::refresh`] reads them again.
pub fn embedded(connection: Uuid, window: &mut Window, cx: &mut App) -> Entity<Sizes> {
    let saved = Saved {
        connection: Some(connection),
        ..Saved::default()
    };
    cx.new(|cx| Sizes {
        is_embedded: true,
        ..Sizes::open(saved, window, cx)
    })
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// Empty for all of them.
    schema: String,
    /// Whether indexes are listed instead of tables.
    indexes: bool,
    /// Without the pebbles.
    list: bool,
}

/// A table with the schema it is in.
#[derive(Clone, Debug)]
struct Sized {
    schema: Arc<str>,
    size: RelationSize,
}

impl Sized {
    /// Partitions are counted with their table as well as on their own, if the
    /// server lists them.
    fn is_whole(&self) -> bool {
        self.size.kind != RelationKind::PartitionedTable || self.size.toast.is_none()
    }
}

/// One table or one index.
#[derive(Clone, Debug)]
struct Row {
    object: ObjectRef,
    /// What the columns show, in their order.
    values: Vec<Value>,
    bytes: u64,
    /// Whether it counts, see [`Sized::is_whole`].
    is_whole: bool,
    most: Most,
}

/// What most of the space goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Most {
    /// With how much that is.
    Rows(u64),
    LongValues,
    Indexes,
    /// It is an index itself.
    All,
}

impl Most {
    fn of(size: &RelationSize) -> Self {
        let long = size.toast.unwrap_or_default();
        if long > size.table && long > size.indexes {
            Self::LongValues
        } else if size.indexes > size.table {
            Self::Indexes
        } else {
            Self::Rows(size.table)
        }
    }

    fn describe(self, total: u64) -> String {
        let all = bytes(total);
        match self {
            Self::Rows(rows) if rows < total => format!("{all}, of which {} rows", bytes(rows)),
            Self::LongValues => format!("{all}, mostly long values"),
            Self::Indexes => format!("{all}, mostly indexes"),
            Self::Rows(_) | Self::All => all,
        }
    }
}

#[derive(Clone, Debug, PartialEq, PartialOrd)]
enum Value {
    Text(String),
    Rows(Option<u64>),
    Bytes(u64),
}

impl Value {
    fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Rows(None) => "unknown".into(),
            Self::Rows(Some(rows)) => grouped(usize::try_from(*rows).unwrap_or(usize::MAX)),
            Self::Bytes(number) => bytes(*number),
        }
    }

    /// Names regardless of case, so that they stand where one looks for them.
    fn compare(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => (a.to_lowercase(), a).cmp(&(b.to_lowercase(), b)),
            _ => self.partial_cmp(other).unwrap_or(std::cmp::Ordering::Equal),
        }
    }
}

const TABLES: &[(&str, f32)] = &[
    ("Table", 28.),
    ("Total", 14.),
    ("Rows take up", 14.),
    ("Indexes", 14.),
    ("Long values", 15.),
    ("Rows, about", 15.),
];
/// For servers that keep long values among the rows.
const TABLES_WITHOUT_LONG: &[(&str, f32)] = &[
    ("Table", 34.),
    ("Total", 16.),
    ("Rows take up", 16.),
    ("Indexes", 16.),
    ("Rows, about", 18.),
];
const INDEXES: &[(&str, f32)] = &[("Index", 44.), ("Size", 16.), ("Table", 40.)];

/// Narrower than this, and the table is scrolled.
const NARROWEST: f32 = 760.;
/// The height of the pebbles.
const PEBBLES: f32 = 330.;
const GAP: f32 = 6.;

/// With the schema if there are several.
fn name_of(size: &Sized, all: bool) -> String {
    match all {
        true => format!("{}.{}", size.schema, size.size.name),
        false => size.size.name.clone(),
    }
}

fn table_rows(all: bool, sizes: &[Sized]) -> Vec<Row> {
    let row = |sized: &Sized| {
        let size = &sized.size;
        let mut values = vec![
            Value::Text(name_of(sized, all)),
            Value::Bytes(size.total()),
            Value::Bytes(size.table),
            Value::Bytes(size.indexes),
        ];
        values.extend(size.toast.map(Value::Bytes));
        values.push(Value::Rows(size.estimated_rows));
        Row {
            object: ObjectRef::new(
                ObjectKind::Relation(size.kind),
                ObjectName::new(&*sized.schema, size.name.clone()),
            ),
            values,
            bytes: size.total(),
            is_whole: sized.is_whole(),
            most: Most::of(size),
        }
    };
    sizes.iter().map(row).collect()
}

fn index_rows(all: bool, sizes: &[Sized]) -> Vec<Row> {
    let rows = sizes.iter().flat_map(|sized| {
        sized.size.index_sizes.iter().map(move |index| Row {
            object: ObjectRef::new(
                ObjectKind::Index,
                ObjectName::new(&*sized.schema, sized.size.name.clone()),
            )
            .with_detail(&index.name),
            values: vec![
                Value::Text(index.name.clone()),
                Value::Bytes(index.bytes),
                Value::Text(name_of(sized, all)),
            ],
            bytes: index.bytes,
            is_whole: sized.is_whole(),
            most: Most::All,
        })
    });
    rows.collect()
}

/// The largest first, until the user sorts by something else.
fn sort(rows: &mut [Row], column: usize, descending: bool) {
    rows.sort_by(|a, b| {
        let order = a.values[column].compare(&b.values[column]);
        let order = if descending { order.reverse() } else { order };
        // The same order every time.
        order.then_with(|| a.values[0].compare(&b.values[0]))
    });
}

#[derive(Default)]
struct List {
    columns: &'static [(&'static str, f32)],
    rows: Vec<Row>,
    sorted: (usize, bool),
    /// The room there is for the columns.
    width: f32,
}

impl List {
    fn new(kept: &Kept, sizes: &[Sized]) -> Self {
        let all = kept.schema.is_empty();
        let (columns, mut rows) = match kept.indexes {
            true => (INDEXES, index_rows(all, sizes)),
            false => {
                let has_long = sizes.iter().all(|sized| sized.size.toast.is_some());
                let columns = if has_long {
                    TABLES
                } else {
                    TABLES_WITHOUT_LONG
                };
                (columns, table_rows(all, sizes))
            }
        };
        sort(&mut rows, 1, true);
        Self {
            columns,
            rows,
            sorted: (1, true),
            width: NARROWEST,
        }
    }
}

impl TableDelegate for List {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, ix: usize, _: &App) -> Column {
        let (name, share) = self.columns[ix];
        let all = self.width.max(NARROWEST);
        let width_of = |share: f32| (all * share / 100.).floor();
        // The last one takes what is left by the others.
        let width = match self.columns.split_last() {
            Some((_, others)) if ix == others.len() => {
                all - others
                    .iter()
                    .map(|(_, share)| width_of(*share))
                    .sum::<f32>()
            }
            _ => width_of(share),
        };
        let column = Column::new(name, name).width(px(width)).movable(false);
        let column = match self.rows.first().map(|row| &row.values[ix]) {
            Some(Value::Text(_)) | None => column,
            _ => column.text_right(),
        };
        match self.sorted {
            (sorted, true) if sorted == ix => column.descending(),
            (sorted, false) if sorted == ix => column.ascending(),
            _ => column.sortable(),
        }
    }

    fn perform_sort(
        &mut self,
        column: usize,
        order: ColumnSort,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        self.sorted = match order {
            ColumnSort::Ascending => (column, false),
            ColumnSort::Descending => (column, true),
            ColumnSort::Default => (1, true),
        };
        sort(&mut self.rows, self.sorted.0, self.sorted.1);
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let value = &self.rows[row].values[column];
        let is_quiet = matches!(value, Value::Bytes(0) | Value::Rows(None));
        div()
            .w_full()
            .truncate()
            .when(is_quiet, |this| this.text_color(cx.look().quiet))
            .child(value.text())
    }

    fn cell_text(&self, row: usize, column: usize, _: &App) -> String {
        self.rows[row].values[column].text()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
    }
}

/// Something that is drawn as large as it is.
struct Pebble {
    /// `None` for all that are too small.
    object: Option<ObjectRef>,
    name: SharedString,
    about: SharedString,
    bytes: u64,
    most: Option<Most>,
}

fn pebbles(rows: &[Row]) -> Vec<Pebble> {
    let mut rows: Vec<_> = rows.iter().filter(|row| row.is_whole).collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.bytes));
    let sizes: Vec<_> = rows.iter().map(|row| row.bytes).collect();
    let (large, small) = rows.split_at(pebbles::shown(&sizes));
    let small: Vec<_> = small.iter().filter(|row| row.bytes > 0).collect();
    let mut all: Vec<_> = large
        .iter()
        .map(|row| Pebble {
            object: Some(row.object.clone()),
            name: row.values[0].text().into(),
            about: row.most.describe(row.bytes).into(),
            bytes: row.bytes,
            most: Some(row.most),
        })
        .collect();
    if !small.is_empty() {
        let total = small.iter().map(|row| row.bytes).sum();
        let at = all.partition_point(|pebble| pebble.bytes >= total);
        all.insert(
            at,
            Pebble {
                object: None,
                name: format!("{} others", grouped(small.len())).into(),
                about: bytes(total).into(),
                bytes: total,
                most: None,
            },
        );
    }
    all
}

/// The background, and what can be read on it.
fn colors_of(most: Option<Most>, look: &ui::Look) -> (Hsla, Hsla) {
    match most {
        Some(Most::Rows(_)) => look.row_tag,
        Some(Most::Indexes | Most::All) => look.key_tag,
        Some(Most::LongValues) => look.development,
        None => (look.raised, look.text),
    }
}

pub struct Sizes {
    connection: Option<Uuid>,
    kept: Kept,
    /// Whether it is a part of another page.
    is_embedded: bool,
    content: Content,
    sizes: Vec<Sized>,
    /// Schemas that couldn't be read.
    unread: Option<SharedString>,
    pebbles: Vec<Pebble>,
    /// The width of the page, once it was drawn.
    width: f32,
    table: Entity<TableState<List>>,
    focus_handle: FocusHandle,
    _events: Vec<Subscription>,
}

enum Content {
    Offline,
    Reading(#[allow(dead_code, reason = "dropping it stops the work")] Task<()>),
    Failed(SharedString),
    Ready,
}

impl EventEmitter<DocumentEvent> for Sizes {}

impl Document for Sizes {
    const KIND: &'static str = "sizes";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|cx| {
            TableState::new(List::default(), window, cx)
                .sortable(true)
                .col_selectable(false)
        });
        let connections = State::global(cx).connections.clone();
        let events = vec![
            cx.subscribe(&connections, |this, _, event, cx| match event {
                ConnectionsEvent::Opened(id) if this.connection == Some(*id) => this.refresh(cx),
                _ => {}
            }),
            cx.subscribe_in(&table, window, |this, _, event, window, cx| {
                if let TableEvent::DoubleClickedRow(row) = event {
                    this.open_row(*row, window, cx);
                }
            }),
            // The pebble of the selected row has a line around it.
            cx.observe(&table, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            connection: saved.connection,
            kept: serde_json::from_value(saved.state).unwrap_or_default(),
            is_embedded: false,
            content: Content::Offline,
            sizes: Vec::new(),
            unread: None,
            pebbles: Vec::new(),
            width: NARROWEST,
            table,
            focus_handle: cx.focus_handle(),
            _events: events,
        };
        this.refresh(cx);
        this
    }

    fn save(&self, _: &App) -> Saved {
        Saved {
            connection: self.connection,
            state: serde_json::to_value(&self.kept).unwrap_or_default(),
            text: String::new(),
        }
    }

    fn title(&self, _: &App) -> SharedString {
        match self.kept.schema.is_empty() {
            true => "Sizes".into(),
            false => format!("Sizes of {}", self.kept.schema).into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::ChartColumn
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl Sizes {
    /// Reads all sizes again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let connections = State::global(cx).connections.read(cx);
        let connection = self.connection.and_then(|id| connections.connection(id));
        let Some(connection) = connection.cloned() else {
            self.content = Content::Offline;
            return cx.notify();
        };
        let schema = self.kept.schema.clone();
        self.content = Content::Reading(cx.spawn(async move |this, cx| {
            let read = async {
                let schemas = match schema.is_empty() {
                    false => vec![schema],
                    true => {
                        let list = connection.introspect(Introspect::default());
                        let list = list.recv().await.map_err(|_| None)?;
                        let list = list.map_err(|error| Some(error.message))?;
                        let own = list.schemas.iter().filter(|schema| !schema.system);
                        own.map(|schema| schema.name.clone()).collect()
                    }
                };
                let (mut all, mut failed) = (Vec::new(), Vec::new());
                for schema in schemas {
                    let sizes = connection.sizes(&schema, None).recv().await;
                    match sizes.map_err(|_| None)? {
                        Ok(sizes) => {
                            let schema: Arc<str> = schema.into();
                            all.extend(sizes.into_iter().map(|size| Sized {
                                schema: schema.clone(),
                                size,
                            }));
                        }
                        Err(error) => failed.push((schema, error.message)),
                    }
                }
                match (all.is_empty(), failed.first()) {
                    (true, Some((_, error))) => Err(Some(error.clone())),
                    _ => Ok((all, failed)),
                }
            };
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                this.content = match result {
                    Ok((sizes, failed)) => {
                        this.sizes = sizes;
                        this.unread = failed.first().map(|(schema, error)| {
                            let more = match failed.len() {
                                1 => String::new(),
                                all => format!(" and {} more", all - 1),
                            };
                            format!("Without {schema}{more}, which can't be read: {error}").into()
                        });
                        this.fill(cx);
                        Content::Ready
                    }
                    Err(Some(error)) => Content::Failed(error.into()),
                    Err(None) => Content::Offline,
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn fill(&mut self, cx: &mut Context<Self>) {
        let mut list = List::new(&self.kept, &self.sizes);
        list.width = self.width;
        self.pebbles = pebbles(&list.rows);
        self.table.update(cx, |table, cx| {
            *table.delegate_mut() = list;
            table.clear_selection(cx);
            table.refresh(cx);
        });
    }

    /// The columns share the width that there is.
    fn fit(&mut self, width: f32, cx: &mut Context<Self>) {
        self.width = width;
        self.table.update(cx, |table, cx| {
            table.delegate_mut().width = width;
            table.refresh(cx);
        });
        cx.notify();
    }

    fn change(&mut self, change: impl FnOnce(&mut Kept), cx: &mut Context<Self>) {
        let had_indexes = self.kept.indexes;
        change(&mut self.kept);
        if had_indexes != self.kept.indexes {
            self.fill(cx);
        }
        cx.emit(DocumentEvent::Changed);
        cx.notify();
    }

    fn select(&mut self, object: &ObjectRef, window: &mut Window, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let mut rows = table.delegate().rows.iter();
            if let Some(row) = rows.position(|row| row.object == *object) {
                table.set_selected_row(row, cx);
                table.focus_handle(cx).focus(window, cx);
            }
        });
    }

    fn open_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.table.read(cx).delegate().rows.get(row);
        if let (Some(connection), Some(row)) = (self.connection, row) {
            let object = row.object.clone();
            window.defer(cx, move |window, cx| {
                object::open(connection, object, Page::Overview, window, cx);
            });
        }
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
        }
    }

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_ready = matches!(self.content, Content::Ready);
        let whole = self.sizes.iter().filter(|sized| sized.is_whole());
        let total: u64 = match self.kept.indexes {
            true => whole.map(|sized| sized.size.indexes).sum(),
            false => whole.map(|sized| sized.size.total()).sum(),
        };
        let what = if self.kept.indexes { "index" } else { "table" };
        let note = match self.kept.list {
            true => String::new(),
            false => format!("A pebble for each {what}, as big as its share"),
        };
        let segments = |id, titles, at, change: fn(&mut Kept, usize)| {
            let this = cx.weak_entity();
            ui::segments(id, titles, at, move |ix, _, cx| {
                let _ = this.update(cx, |this, cx| this.change(|kept| change(kept, ix), cx));
            })
        };
        let of = ["Tables", "Indexes"];
        let this = cx.weak_entity();
        let (is_embedded, indexes) = (self.is_embedded, self.kept.indexes);
        let more = move |_: &mut Window, _: &mut App| {
            let entry = |title: &'static str, group, act: fn(&mut Self, &mut Context<Self>)| {
                let this = this.clone();
                Entry::new(title, group, move |_, cx| {
                    let _ = this.update(cx, act);
                })
            };
            let kinds = [
                entry("Tables", "of", |this, cx| {
                    this.change(|kept| kept.indexes = false, cx);
                })
                .checked(!indexes),
                entry("Indexes", "of", |this, cx| {
                    this.change(|kept| kept.indexes = true, cx);
                })
                .checked(indexes),
            ];
            let kinds = kinds.into_iter().filter(|_| is_embedded);
            kinds
                .chain([entry("Refresh", "read", Self::refresh)])
                .collect()
        };
        ui::bar()
            .px(size(20.))
            .gap(size(12.))
            .when(!self.is_embedded, |bar| {
                bar.child(segments(
                    "sizes-of",
                    of,
                    usize::from(self.kept.indexes),
                    |kept, ix| kept.indexes = ix == 1,
                ))
            })
            .when(is_ready && total > 0, |bar| {
                bar.child(
                    div()
                        .flex_shrink_0()
                        .part_title()
                        .text_size(size(17.))
                        .child(format!("Where {} go", bytes(total))),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .body()
                        .text_color(cx.look().quiet)
                        .child(note),
                )
            })
            .child(ui::gap())
            .child(segments(
                "sizes-as",
                ["Pebbles", "List"],
                usize::from(self.kept.list),
                |kept, ix| kept.list = ix == 1,
            ))
            .child(match self.is_embedded {
                true => ui::menus::more_button("sizes-more", more, cx),
                false => ui::icon_button("refresh", IconName::RefreshCw, "Refresh", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                    .into_any_element(),
            })
    }

    fn pebbles(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *cx.look();
        let table = self.table.read(cx);
        let rows = &table.delegate().rows;
        let selected = table.selected_row().and_then(|row| rows.get(row));
        let selected = selected.map(|row| row.object.clone());
        let sizes: Vec<_> = self.pebbles.iter().map(|pebble| pebble.bytes).collect();
        // The gap is taken off of each, so there is one more at the end.
        let places = pebbles::lay_out(&sizes, self.width + GAP, PEBBLES + GAP);
        let all = self.pebbles.iter().zip(places).enumerate();
        let all = all.map(|(ix, (pebble, place))| {
            let (width, height) = ((place.width - GAP).max(2.), (place.height - GAP).max(2.));
            let is_chosen = pebble.object.is_some() && pebble.object == selected;
            let has_room = width >= 60. && height >= 48.;
            let tip = format!("{}: {}", pebble.name, pebble.about);
            let object = pebble.object.clone();
            let (background, color) = colors_of(pebble.most, &look);
            v_flex()
                .id(("pebble", ix))
                .test_support()
                .role(Role::Button)
                .aria_label(tip.clone())
                .absolute()
                .left(px(place.x))
                .top(px(place.y))
                .w(px(width))
                .h(px(height))
                .overflow_hidden()
                .rounded(px(16_f32.min(width / 2.).min(height / 2.)))
                .bg(background)
                .text_color(color)
                .border_2()
                .border_color(if is_chosen {
                    look.accent
                } else {
                    transparent_black()
                })
                .when(has_room, |this| {
                    this.px(px(12.))
                        .py(px(10.))
                        .child(
                            div()
                                .truncate()
                                .title_font()
                                .body()
                                .child(pebble.name.clone()),
                        )
                        .child(div().truncate().small_text().child(pebble.about.clone()))
                })
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .when_some(object, |this, object| {
                    this.cursor_pointer()
                        .hover(|this| this.border_color(look.line))
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            this.select(&object, window, cx);
                            if event.click_count() == 2
                                && let Some(row) = this.table.read(cx).selected_row()
                            {
                                this.open_row(row, window, cx);
                            }
                        }))
                })
        });
        div()
            .relative()
            .flex_shrink_0()
            .w_full()
            .h(px(PEBBLES))
            .children(all.collect::<Vec<_>>())
    }

    fn ready(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.table.read(cx).delegate().rows.is_empty() {
            return match self.kept.indexes {
                true => ui::empty(Scene::Dive, "No indexes", "Nothing here has an index."),
                false => ui::empty(Scene::Dive, "No tables", "Nothing here takes up space."),
            }
            .into_any_element();
        }
        let this = cx.weak_entity();
        let has_pebbles = !self.kept.list && !self.pebbles.is_empty();
        v_flex()
            .id("sizes")
            .size_full()
            .px(size(20.))
            .pt(size(6.))
            .gap(size(18.))
            .child(
                // Only to know the width.
                canvas(
                    move |bounds, window, cx| {
                        let width = f32::from(bounds.size.width);
                        let known = this.read_with(cx, |this, _| this.width);
                        if known.is_ok_and(|known| (known - width).abs() < 1.) {
                            return;
                        }
                        window.on_next_frame(move |_, cx| {
                            let _ = this.update(cx, |this, cx| this.fit(width, cx));
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .left(size(20.))
                .right(size(20.))
                .h(px(1.)),
            )
            .when(has_pebbles, |view| view.child(self.pebbles(cx)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(120.))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let row = this.table.read(cx).selected_row();
                        if let ("enter", Some(row)) = (event.keystroke.key.as_str(), row) {
                            this.open_row(row, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        DataTable::new(&self.table)
                            .small()
                            .bordered(false)
                            .accessibility_label("Sizes"),
                    )
                    .child(ui::round_corners(14., cx.look().sheet)),
            )
            .into_any_element()
    }
}

impl Focusable for Sizes {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Sizes {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.content {
            Content::Offline => ui::empty(
                Scene::Sleep,
                "Not connected",
                "This page needs its connection.",
            )
            .child(
                ui::plain_button("connect", "Connect")
                    .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
            )
            .into_any_element(),
            Content::Reading(_) => ui::empty(
                Scene::Peek,
                "Adding up sizes…",
                "The server has to look at every file for this.",
            )
            .into_any_element(),
            Content::Failed(error) => {
                ui::empty(Scene::Dive, "The sizes can't be read", error.clone())
                    .child(
                        ui::plain_button("again", "Try again")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .into_any_element()
            }
            Content::Ready => self.ready(cx),
        };
        let unread = self.unread.clone();
        let unread = unread.filter(|_| matches!(self.content, Content::Ready));
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(self.bar(cx))
            .children(unread.map(|text| ui::banner(text, true, cx)))
            .child(div().relative().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use otterbase_core::catalog::{IndexSize, RelationKind, RelationSize};

    use gpui_kit::{TestAppContext, component::table::TableDelegate as _};
    use otterbase_core::{ConnectionProfile, parse_url};
    use otterbase_store::Store;

    use super::{Content, Kept, List, Most, Sized, embedded, pebbles, sort};
    use crate::{
        state::State,
        tests::{self, TestApp},
    };

    fn size(name: &str, table: u64, indexes: &[(&str, u64)]) -> Sized {
        let index = |(name, bytes): &(&str, u64)| IndexSize {
            name: (*name).into(),
            bytes: *bytes,
        };
        let size = RelationSize {
            name: name.into(),
            kind: RelationKind::Table,
            estimated_rows: None,
            table,
            toast: Some(0),
            indexes: indexes.iter().map(|(_, bytes)| bytes).sum(),
            index_sizes: indexes.iter().map(index).collect(),
        };
        Sized {
            schema: "shop".into(),
            size,
        }
    }

    #[test]
    fn the_largest_comes_first() {
        let sizes = [
            size("b", 10, &[("b_1", 5), ("b_2", 50)]),
            size("A", 20, &[("A_1", 10)]),
            size("c", 30, &[]),
        ];
        let names = |list: &List| -> Vec<String> {
            list.rows.iter().map(|row| row.values[0].text()).collect()
        };
        let mut kept = Kept {
            schema: "shop".into(),
            ..Kept::default()
        };
        let mut tables = List::new(&kept, &sizes);
        assert_eq!(names(&tables), ["b", "A", "c"]);
        sort(&mut tables.rows, 0, false);
        assert_eq!(names(&tables), ["A", "b", "c"]);
        kept.indexes = true;
        assert_eq!(names(&List::new(&kept, &sizes)), ["b_2", "A_1", "b_1"]);
        // Of a whole database, names say where they are.
        let all = List::new(&Kept::default(), &sizes);
        assert_eq!(names(&all), ["shop.b", "shop.A", "shop.c"]);
    }

    #[test]
    fn a_pebble_says_what_takes_the_space() {
        let mut sizes = vec![
            size("views", 470, &[("views_url", 310)]),
            size("tiny", 1, &[]),
            size("small", 2, &[]),
            size("log", 100, &[("log_at", 400)]),
            size("images", 1, &[]),
        ];
        sizes[4].size.toast = Some(300);
        // Its partitions are there on their own.
        let mut parent = size("all_logs", 100, &[("log_at", 400)]);
        parent.size.kind = RelationKind::PartitionedTable;
        sizes.push(parent);
        let list = List::new(&Kept::default(), &sizes);
        let found = pebbles(&list.rows);
        let texts = found.iter().map(|it| format!("{}: {}", it.name, it.about));
        let texts: Vec<_> = texts.collect();
        assert_eq!(
            texts,
            [
                "shop.views: 780 bytes, of which 470 bytes rows",
                "shop.log: 500 bytes, mostly indexes",
                "shop.images: 301 bytes, mostly long values",
                "2 others: 3 bytes",
            ]
        );
        assert_eq!(found[3].object, None);
        assert_eq!(found[1].most, Some(Most::Indexes));
    }

    #[test]
    fn tabs_of_older_versions_still_open() {
        let kept: Kept = serde_json::from_str(r#"{"schema": "shop", "indexes": true}"#).unwrap();
        assert!(kept.schema == "shop" && kept.indexes && !kept.list);
    }

    /// Needs no server.
    #[gpui_kit::test]
    fn as_a_part_of_another_page_it_shows_all_schemas(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.db");
        std::fs::write(&path, "").unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let params = parse_url(path.to_str().unwrap()).unwrap().0;
        let id = tests::connect_to(&mut app, ConnectionProfile::new(params));
        app.update(|_, cx| {
            let connections = State::global(cx).connections.read(cx);
            let open = connections.connection(id).unwrap().clone();
            let session = open.open_session().recv_blocking().unwrap().unwrap();
            let make = "create table otters (id integer primary key, name text);
                create index by_name on otters (name)";
            gpui_kit::block_on(session.fetch(make)).unwrap();
        });
        let view = app.update(|window, cx| embedded(id, window, cx));
        app.wait(|_, cx| matches!(view.read(cx).content, Content::Ready));
        app.update(|_, cx| {
            let table = view.read(cx).table.read(cx);
            assert_eq!(table.delegate().cell_text(0, 0, cx), "main.otters");
        });
        app.update(|_, cx| {
            view.update(cx, |view, cx| view.change(|kept| kept.indexes = true, cx));
            let table = view.read(cx).table.read(cx);
            assert_eq!(table.delegate().cell_text(0, 0, cx), "by_name");
        });
    }
}
