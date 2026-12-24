//! How much space the tables and indexes of a schema take up.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _,
        button::ButtonVariants as _,
        h_flex,
        spinner::Spinner,
        tab::{Tab, TabBar},
        table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::{ObjectKind, ObjectName, ObjectRef, RelationKind, RelationSize};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    features::object::{self, Page},
    registry::{Document, DocumentEvent, Registry, Saved, TreeAction, TreeNode},
    shell,
    state::{State, connections::ConnectionsEvent},
    ui::{bytes, grouped},
};

pub fn register(registry: &mut Registry) {
    registry.document::<Sizes>();
    registry.tree_action(TreeAction::new(
        "Table and index sizes",
        "1 open",
        |node, _| matches!(node, TreeNode::Object { object, .. } if object.kind == ObjectKind::Schema),
        |node, window, cx| {
            if let TreeNode::Object { connection, object } = node {
                open(*connection, &object.name.schema, window, cx);
            }
        },
    ).rare());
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
        indexes: false,
    };
    let saved = Saved {
        connection: Some(connection),
        state: serde_json::to_value(kept).unwrap_or_default(),
        text: String::new(),
    };
    shell::open::<Sizes>(saved, window, cx);
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    schema: String,
    /// Whether indexes are listed instead of tables.
    indexes: bool,
}

/// One table or one index.
#[derive(Clone, Debug)]
struct Row {
    object: ObjectRef,
    /// What the columns show, in their order.
    values: Vec<Value>,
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
    ("Table", 260.),
    ("Rows, about", 130.),
    ("Total", 110.),
    ("Rows take up", 120.),
    ("Long values", 120.),
    ("Indexes", 110.),
];
/// For servers that keep long values among the rows.
const TABLES_WITHOUT_LONG: &[(&str, f32)] = &[
    ("Table", 260.),
    ("Rows, about", 130.),
    ("Total", 110.),
    ("Rows take up", 120.),
    ("Indexes", 110.),
];
const INDEXES: &[(&str, f32)] = &[("Index", 320.), ("Table", 260.), ("Size", 110.)];

fn table_rows(schema: &str, sizes: &[RelationSize]) -> Vec<Row> {
    let row = |size: &RelationSize| {
        let mut values = vec![
            Value::Text(size.name.clone()),
            Value::Rows(size.estimated_rows),
            Value::Bytes(size.total()),
            Value::Bytes(size.table),
        ];
        values.extend(size.toast.map(Value::Bytes));
        values.push(Value::Bytes(size.indexes));
        Row {
            object: relation(schema, size),
            values,
        }
    };
    sizes.iter().map(row).collect()
}

fn index_rows(schema: &str, sizes: &[RelationSize]) -> Vec<Row> {
    let rows = sizes.iter().flat_map(|size| {
        size.index_sizes.iter().map(|index| Row {
            object: ObjectRef::new(
                ObjectKind::Index,
                ObjectName::new(schema, size.name.clone()),
            )
            .with_detail(&index.name),
            values: vec![
                Value::Text(index.name.clone()),
                Value::Text(size.name.clone()),
                Value::Bytes(index.bytes),
            ],
        })
    });
    rows.collect()
}

fn relation(schema: &str, size: &RelationSize) -> ObjectRef {
    ObjectRef::new(
        ObjectKind::Relation(size.kind),
        ObjectName::new(schema, size.name.clone()),
    )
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
}

impl List {
    fn new(kept: &Kept, sizes: &[RelationSize]) -> Self {
        let (columns, mut rows) = match kept.indexes {
            true => (INDEXES, index_rows(&kept.schema, sizes)),
            false => {
                let has_long = sizes.iter().all(|size| size.toast.is_some());
                let columns = if has_long {
                    TABLES
                } else {
                    TABLES_WITHOUT_LONG
                };
                (columns, table_rows(&kept.schema, sizes))
            }
        };
        sort(&mut rows, 2, true);
        Self {
            columns,
            rows,
            sorted: (2, true),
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
        let (name, width) = self.columns[ix];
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
            ColumnSort::Default => (2, true),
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
        let is_muted = matches!(value, Value::Bytes(0) | Value::Rows(None));
        div()
            .w_full()
            .truncate()
            .when(is_muted, |this| {
                this.text_color(cx.theme().muted_foreground)
            })
            .child(value.text())
    }

    fn cell_text(&self, row: usize, column: usize, _: &App) -> String {
        self.rows[row].values[column].text()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .p_4()
            .text_color(cx.theme().muted_foreground)
            .child("Nothing here takes up space")
    }
}

pub struct Sizes {
    connection: Option<Uuid>,
    kept: Kept,
    content: Content,
    sizes: Vec<RelationSize>,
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
                ConnectionsEvent::Opened(id) if this.connection == Some(*id) => this.read(cx),
                _ => {}
            }),
            cx.subscribe_in(&table, window, |this, _, event, window, cx| {
                if let TableEvent::DoubleClickedRow(row) = event {
                    this.open_row(*row, window, cx);
                }
            }),
        ];
        let mut this = Self {
            connection: saved.connection,
            kept: serde_json::from_value(saved.state).unwrap_or_default(),
            content: Content::Offline,
            sizes: Vec::new(),
            table,
            focus_handle: cx.focus_handle(),
            _events: events,
        };
        this.read(cx);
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
        format!("Sizes of {}", self.kept.schema).into()
    }

    fn icon(&self) -> IconName {
        IconName::ChartColumn
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl Sizes {
    fn read(&mut self, cx: &mut Context<Self>) {
        let connections = State::global(cx).connections.read(cx);
        let connection = self.connection.and_then(|id| connections.connection(id));
        let Some(connection) = connection else {
            self.content = Content::Offline;
            return cx.notify();
        };
        let sizes = connection.sizes(&self.kept.schema, None);
        self.content = Content::Reading(cx.spawn(async move |this, cx| {
            let sizes = sizes.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.content = match sizes {
                    Ok(Ok(sizes)) => {
                        this.sizes = sizes;
                        this.fill(cx);
                        Content::Ready
                    }
                    Ok(Err(error)) => Content::Failed(error.message.into()),
                    Err(_) => Content::Offline,
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn fill(&mut self, cx: &mut Context<Self>) {
        let list = List::new(&self.kept, &self.sizes);
        self.table.update(cx, |table, cx| {
            *table.delegate_mut() = list;
            table.clear_selection(cx);
            table.refresh(cx);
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

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Partitions are counted with their table as well as on their own.
        let whole = self
            .sizes
            .iter()
            .filter(|size| size.kind != RelationKind::PartitionedTable);
        let total: u64 = whole.map(RelationSize::total).sum();
        h_flex()
            .flex_shrink_0()
            .h_10()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                TabBar::new("pages")
                    .segmented()
                    .small()
                    .selected_index(usize::from(self.kept.indexes))
                    .child(Tab::new().label("Tables"))
                    .child(Tab::new().label("Indexes"))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.kept.indexes = *ix == 1;
                        this.fill(cx);
                        cx.emit(DocumentEvent::Changed);
                        cx.notify();
                    })),
            )
            .when(matches!(self.content, Content::Ready), |bar| {
                bar.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{} in all", bytes(total))),
                )
            })
            .child(div().flex_1())
            .child(
                crate::ui::button("refresh")
                    .icon(IconName::RefreshCw)
                    .small()
                    .ghost()
                    .tooltip("Read it again")
                    .on_click(cx.listener(|this, _, _, cx| this.read(cx))),
            )
    }
}

impl Focusable for Sizes {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Sizes {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let center = || {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(cx.theme().muted_foreground)
        };
        let content = match &self.content {
            Content::Offline => center()
                .child("This tab needs its connection.")
                .child(
                    crate::ui::button("connect")
                        .label("Connect")
                        .outline()
                        .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                )
                .into_any_element(),
            Content::Reading(_) => center().child(Spinner::new()).into_any_element(),
            Content::Failed(error) => center().child(error.clone()).into_any_element(),
            Content::Ready => DataTable::new(&self.table)
                .bordered(false)
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(self.toolbar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use otterbase_core::catalog::{IndexSize, RelationKind, RelationSize};

    use super::{Kept, List, sort};

    fn size(name: &str, table: u64, indexes: &[(&str, u64)]) -> RelationSize {
        let index = |(name, bytes): &(&str, u64)| IndexSize {
            name: (*name).into(),
            bytes: *bytes,
        };
        RelationSize {
            name: name.into(),
            kind: RelationKind::Table,
            estimated_rows: None,
            table,
            toast: Some(0),
            indexes: indexes.iter().map(|(_, bytes)| bytes).sum(),
            index_sizes: indexes.iter().map(index).collect(),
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
        let mut kept = Kept::default();
        let mut tables = List::new(&kept, &sizes);
        assert_eq!(names(&tables), ["b", "A", "c"]);
        sort(&mut tables.rows, 0, false);
        assert_eq!(names(&tables), ["A", "b", "c"]);
        kept.indexes = true;
        assert_eq!(names(&List::new(&kept, &sizes)), ["b_2", "A_1", "b_1"]);
    }
}
