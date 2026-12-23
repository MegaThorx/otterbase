//! Looks for a value in many tables, one after another.

mod run;
mod view;

use gpui_kit::{App, Window, component::setting::NumberFieldOptions};
use otterbase_core::catalog::{ObjectKind, ObjectName, ObjectRef};
use uuid::Uuid;

use self::view::SearchView;
use crate::{
    registry::{Command, Menu, Registry, Saved, Setting, SettingRow, TreeAction, TreeNode, number},
    shell,
    state::State,
};

/// Seconds after which a table is given up on.
static TIME: Setting<u32> = Setting::new("search.seconds_per_table", 30);

pub fn register(registry: &mut Registry) {
    registry.document::<SearchView>();
    registry.command(
        Command::new("search.values", "Search in tables", |window, cx| {
            if let Some(id) = State::global(cx).connections.read(cx).active() {
                open(id, None, window, cx);
            }
        })
        .menu(Menu::Connection, "4 search")
        .shortcut("secondary-shift-f")
        .enabled(|cx| {
            let connections = State::global(cx).connections.read(cx);
            connections.active().is_some_and(|id| can_search(id, cx))
        }),
    );
    registry.tree_action(TreeAction::new(
        "Search in tables",
        "1 open",
        |node, cx| match node {
            TreeNode::Connection(id) => can_search(*id, cx),
            TreeNode::Object { connection, object } => {
                let is_place = matches!(object.kind, ObjectKind::Schema | ObjectKind::Relation(_));
                is_place && can_search(*connection, cx)
            }
            TreeNode::Folder(_) => false,
        },
        |node, window, cx| {
            let place = match node {
                TreeNode::Object { object, .. } => Some(place(object)),
                _ => None,
            };
            open(node.connection(), place, window, cx);
        },
    ));
    registry.setting(SettingRow::new("Search in tables", |_| {
        number(
            &TIME,
            "Seconds for each table",
            "Tables that take longer are given up on",
            NumberFieldOptions {
                min: 1.,
                max: 3600.,
                ..NumberFieldOptions::default()
            },
        )
    }));
}

/// The schema, and the table if it is one.
fn place(object: &ObjectRef) -> ObjectName {
    match object.kind {
        ObjectKind::Schema => ObjectName::new(object.name.name.clone(), ""),
        _ => object.name.clone(),
    }
}

/// Without a connection nobody knows, so the tab says it.
fn can_search(id: Uuid, cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    let connection = connections.connection(id);
    connection.is_none_or(|connection| connection.capabilities().value_search)
}

/// Opens a tab that searches everything, or only a schema or table.
pub fn open(connection: Uuid, place: Option<ObjectName>, window: &mut Window, cx: &mut App) {
    let saved = Saved {
        connection: Some(connection),
        state: view::state(place.as_ref()),
        ..Saved::default()
    };
    shell::open::<SearchView>(saved, window, cx);
}
