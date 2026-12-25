//! What the tree itself can do with a row.

use gpui_kit::{App, ClipboardItem, Window};
use otterbase_core::catalog::{Introspect, ObjectKind};

use super::ObjectTree;
use crate::{
    features::{catalog, query},
    registry::{Command, Menu, Place, Registry, TreeAction, TreeNode},
    shell,
    state::State,
    ui,
};

pub fn register(registry: &mut Registry) {
    registry.tree_action(TreeAction::new(
        "New query",
        "1 open",
        |node, _| is_kind(node, |kind| kind == ObjectKind::Database),
        |node, window, cx| {
            if let Some(connection) = database(node, cx) {
                query::open("", Some(connection), window, cx);
            }
        },
    ));
    registry.tree_action(TreeAction::new(
        "Refresh",
        "8 again",
        |node, _| {
            is_kind(node, |kind| kind == ObjectKind::Schema)
                || matches!(node, TreeNode::Group { .. })
        },
        refresh,
    ));
    registry.tree_action(TreeAction::new(
        "Copy name",
        "8 again",
        |node, _| matches!(node, TreeNode::Object { .. }),
        |node, _, cx| copy_name(node, cx),
    ));
    registry.command(
        Command::new(
            "object.copy_name",
            "Copy name of the selected object",
            |_, cx| {
                if let Some(node) = selected(cx) {
                    copy_name(&node, cx);
                }
            },
        )
        .shortcut("secondary-c")
        .context("Tree")
        .place(Place::new("With an object chosen in the tree", |cx| {
            matches!(selected(cx), Some(TreeNode::Object { .. }))
        })),
    );
    registry.command(
        Command::new("tree.filter", "Filter objects by name", |window, cx| {
            shell::show_tool::<ObjectTree>(window, cx);
            if let Some(tree) = shell::tool::<ObjectTree>(cx) {
                let filter = tree.read(cx).filter.clone();
                filter.update(cx, |filter, cx| filter.focus(window, cx));
            }
        })
        .menu(Menu::View, "1 tools")
        .shortcut("secondary-alt-f"),
    );
}

/// The selected row of the tree, if the tree is there.
pub fn selected(cx: &App) -> Option<TreeNode> {
    let tree = shell::tool::<ObjectTree>(cx)?;
    tree.read(cx).selected_node().cloned()
}

fn is_kind(node: &TreeNode, matches: fn(ObjectKind) -> bool) -> bool {
    match node {
        TreeNode::Object { object, .. } => matches(object.kind),
        TreeNode::Connection(_) | TreeNode::Folder(_) | TreeNode::Group { .. } => false,
    }
}

/// The connection to the database of this row.
pub fn database(node: &TreeNode, cx: &mut App) -> Option<uuid::Uuid> {
    let TreeNode::Object { connection, object } = node else {
        return None;
    };
    let state = State::global(cx);
    let (connections, catalogs) = (state.connections.clone(), state.catalogs.read(cx));
    let catalog = catalogs.catalog(*connection)?;
    let current = catalog.server.as_ref()?.current_database == object.name.name;
    match current {
        true => Some(*connection),
        false => connections.update(cx, |connections, cx| {
            connections.add_database(*connection, &object.name.name, cx)
        }),
    }
}

fn refresh(node: &TreeNode, _: &mut Window, cx: &mut App) {
    let (connection, schema) = match node {
        TreeNode::Object { connection, object } => (connection, &object.name.schema),
        TreeNode::Group { connection, of, .. } => (connection, &of.schema),
        TreeNode::Connection(_) | TreeNode::Folder(_) => return,
    };
    if schema.is_empty() {
        catalog::refresh(*connection, cx);
    } else {
        let what = Introspect::schema(schema.clone());
        let catalogs = State::global(cx).catalogs.clone();
        catalogs.update(cx, |catalogs, cx| catalogs.read(*connection, what, cx));
    }
}

fn copy_name(node: &TreeNode, cx: &mut App) {
    if let TreeNode::Object { connection, object } = node
        && let Some(dialect) = ui::dialect(*connection, cx)
    {
        let name = ui::sql_name(object, dialect);
        cx.write_to_clipboard(ClipboardItem::new_string(name));
    }
}
