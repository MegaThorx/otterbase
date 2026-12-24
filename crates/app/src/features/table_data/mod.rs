//! Tabs that show the rows of a table or view.

mod document;

use gpui_kit::{App, Context, Entity, Window};
use otterbase_core::{
    catalog::{ObjectKind, ObjectName},
    data::Filter,
};
use uuid::Uuid;

pub use document::TableData;

use crate::{
    registry::{Command, Document as _, Menu, Place, Registry, TreeAction, TreeNode},
    shell,
};

const IN_TABLE: Place = Place::new("In the rows of a table", has_active);

pub fn register(registry: &mut Registry) {
    registry.document::<TableData>();
    registry.tree_action(
        TreeAction::new("Open data", "1 open", is_relation, open_node).on_double_click(),
    );
    registry.command(
        Command::new("table.refresh", "Read rows again", |window, cx| {
            with_active(window, cx, TableData::refresh);
        })
        .menu(Menu::Data, "9 table")
        .shortcut("f5")
        .context("TableData")
        .place(IN_TABLE),
    );
    registry.command(
        Command::new("table.count", "Count all rows", |window, cx| {
            with_active(window, cx, |table, _, cx| table.count(cx));
        })
        .menu(Menu::Data, "9 table")
        .place(IN_TABLE),
    );
    registry.command(
        Command::new("table.back", "Back to the table before", |window, cx| {
            with_active(window, cx, TableData::back);
        })
        .menu(Menu::Data, "9 table")
        .shortcut("alt-left")
        .context("TableData")
        .place(IN_TABLE),
    );
    registry.command(
        Command::new(
            "table.forward",
            "Forward to the next table",
            |window, cx| {
                with_active(window, cx, TableData::forward);
            },
        )
        .menu(Menu::Data, "9 table")
        .shortcut("alt-right")
        .context("TableData")
        .place(IN_TABLE),
    );
}

/// Opens a tab with the rows of a table that meet a filter.
pub fn open(
    connection: Uuid,
    table: ObjectName,
    filter: Filter,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TableData> {
    let saved = document::saved(connection, table, filter);
    let document: Entity<TableData> = shell::open(saved, window, cx);
    document.update(cx, |document, cx| document.load(true, cx));
    document
}

/// Something else has changed the rows of a table. Tabs with changes of their
/// own are left alone.
pub fn read_again(connection: Uuid, table: &ObjectName, cx: &mut App) {
    for tab in shell::all::<TableData>(cx) {
        tab.update(cx, |tab, cx| {
            if tab.connection() == Some(connection)
                && tab.table() == table
                && tab.has_rows()
                && tab.is_kept(cx)
            {
                tab.load(true, cx);
            }
        });
    }
}

fn is_relation(node: &TreeNode, _: &App) -> bool {
    matches!(node, TreeNode::Object { object, .. } if matches!(object.kind, ObjectKind::Relation(_)))
}

fn open_node(node: &TreeNode, window: &mut Window, cx: &mut App) {
    if let TreeNode::Object { connection, object } = node {
        open(
            *connection,
            object.name.clone(),
            Filter::default(),
            window,
            cx,
        );
    }
}

fn has_active(cx: &App) -> bool {
    shell::active::<TableData>(cx).is_some()
}

fn with_active(
    window: &mut Window,
    cx: &mut App,
    act: fn(&mut TableData, &mut Window, &mut Context<TableData>),
) {
    if let Some(table) = shell::active::<TableData>(cx) {
        table.update(cx, |table, cx| act(table, window, cx));
    }
}
