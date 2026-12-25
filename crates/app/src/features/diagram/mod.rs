//! Diagrams of the tables of a database and how they refer to each other.

mod document;
pub mod export;
pub mod picker;
mod saved;
#[cfg(test)]
mod tests;

use gpui_kit::{App, Context, Entity, Window};
use otterbase_core::{
    catalog::{Catalog, ObjectKind, ObjectName, ObjectRef, RelationKind},
    diagram::Contents,
};
use uuid::Uuid;

use crate::{
    features::{model::ModelDocument, table_data},
    registry::{Command, Menu, Place, Registry, TreeAction, TreeNode},
    shell,
    state::{State, links},
    ui::{
        self,
        diagram::{DiagramView, KEYS, TAB},
    },
};
pub use document::DiagramDocument;
use saved::Kept;

pub fn register(registry: &mut Registry) {
    registry.document::<DiagramDocument>();
    for keys in KEYS {
        registry.fixed_keys(*keys);
    }
    registry.tree_action(TreeAction::new(
        "Diagram of all tables",
        "2 view",
        |node, _| schema_of(node).is_some(),
        |node, window, cx| {
            if let Some((connection, schema)) = schema_of(node) {
                open(connection, Contents::schema(schema), window, cx);
            }
        },
    ));
    registry.tree_action(
        TreeAction::new(
            "Diagram with its neighbors",
            "2 view",
            |node, _| table_of(node).is_some(),
            |node, window, cx| {
                if let Some((connection, table)) = table_of(node) {
                    open(connection, Contents::around(table), window, cx);
                }
            },
        )
        .rare_on_tables(),
    );
    registry.command(
        Command::new("diagram.new", "New diagram", new)
            .menu(Menu::View, "3 diagram")
            .place(Place::new("With a connection", |cx| {
                State::global(cx).connections.read(cx).active().is_some()
            })),
    );
    registry.command(
        Command::new("diagram.open", "Open a diagram", saved::choose)
            .menu(Menu::View, "3 diagram")
            .place(Place::new("With a connection", |cx| {
                State::global(cx).connections.read(cx).active().is_some()
            })),
    );
    let mut add = |id, title, shortcut: &'static str, run| {
        let command = Command::new(id, title, run)
            .place(Place::new("In a diagram", |cx| current(cx).is_some()));
        registry.command(match shortcut {
            "" => command,
            _ => command.shortcut(shortcut).context(TAB),
        });
    };
    add(
        "diagram.find",
        "Find a table in the diagram",
        "secondary-f",
        |window, cx| {
            with_view(window, cx, |view, window, cx| view.focus_search(window, cx));
        },
    );
    add("diagram.fit", "Show the whole diagram", "", |window, cx| {
        with_view(window, cx, |view, _, cx| view.fit(cx));
    });
    add(
        "diagram.arrange",
        "Arrange the diagram again",
        "",
        |window, cx| {
            with_view(window, cx, DiagramView::ask_to_arrange);
        },
    );
    registry.command(
        Command::new(
            "diagram.refresh",
            "Read the tables of the diagram again",
            |_, cx| {
                if let Some(document) = shell::active::<DiagramDocument>(cx) {
                    document.update(cx, |document, cx| document.refresh(cx));
                }
            },
        )
        .shortcut("f5")
        .context(TAB)
        .place(Place::new("In a diagram", |cx| {
            shell::active::<DiagramDocument>(cx).is_some()
        })),
    );
}

/// The diagram in the active tab.
fn current(cx: &App) -> Option<Entity<DiagramView>> {
    if let Some(document) = shell::active::<DiagramDocument>(cx) {
        return Some(document.read(cx).view.clone());
    }
    let model = shell::active::<ModelDocument>(cx)?;
    Some(model.read(cx).view.clone())
}

fn with_view(
    window: &mut Window,
    cx: &mut App,
    act: impl FnOnce(&mut DiagramView, &mut Window, &mut Context<DiagramView>),
) {
    if let Some(view) = current(cx) {
        view.update(cx, |view, cx| act(view, window, cx));
    }
}

/// The schema of a row of the tree.
fn schema_of(node: &TreeNode) -> Option<(Uuid, String)> {
    match node {
        TreeNode::Object { connection, object } if object.kind == ObjectKind::Schema => {
            Some((*connection, object.name.schema.clone()))
        }
        _ => None,
    }
}

fn table_of(node: &TreeNode) -> Option<(Uuid, ObjectName)> {
    let TreeNode::Object { connection, object } = node else {
        return None;
    };
    let is_table = matches!(
        object.kind,
        ObjectKind::Relation(
            RelationKind::Table | RelationKind::PartitionedTable | RelationKind::ForeignTable
        )
    );
    is_table.then(|| (*connection, object.name.clone()))
}

/// A table as a row of the tree.
pub fn node_of(connection: Uuid, table: &ObjectName, catalog: Option<&Catalog>) -> TreeNode {
    let relation = catalog.and_then(|catalog| catalog.relation(table));
    let kind = relation.map_or(RelationKind::Table, |relation| relation.kind);
    TreeNode::Object {
        connection,
        object: ObjectRef::new(ObjectKind::Relation(kind), table.clone()),
    }
}

/// Shows a diagram of these tables: the one that was made of them earlier, if
/// there is one.
pub fn open(connection: Uuid, contents: Contents, window: &mut Window, cx: &mut App) {
    let scope = |contents: &Contents| (contents.schema.clone(), contents.around.clone());
    let wanted = scope(&contents);
    let is_tables = wanted == (None, None);
    let known = shell::find::<DiagramDocument>(cx, |document| {
        !is_tables && document.connection == Some(connection) && scope(&document.contents) == wanted
    });
    if let Some(document) = known {
        return shell::show(&document, window, cx);
    }
    let place = links::place(connection, cx).filter(|_| !is_tables);
    let saved = place.map(|place| State::global(cx).store.diagrams().list(&place));
    window
        .spawn(cx, async move |cx| {
            let saved = match saved {
                Some(saved) => saved.recv().await.unwrap_or_default(),
                None => Vec::new(),
            };
            let same = saved.into_iter().find_map(|diagram| {
                let kept = Kept::read(diagram.state)?;
                (scope(&kept.contents) == wanted).then_some(kept)
            });
            let kept = same.unwrap_or_else(|| Kept::new(contents));
            let _ = cx.update(|window, cx| open_kept(connection, kept, window, cx));
        })
        .detach();
}

fn open_kept(
    connection: Uuid,
    kept: Kept,
    window: &mut Window,
    cx: &mut App,
) -> Entity<DiagramDocument> {
    let known = shell::find::<DiagramDocument>(cx, |document| document.id == kept.id);
    if let Some(document) = known {
        shell::show(&document, window, cx);
        return document;
    }
    shell::open(kept.saved(Some(connection)), window, cx)
}

/// An empty one, for tables that the user picks.
fn new(window: &mut Window, cx: &mut App) {
    let Some(connection) = State::global(cx).connections.read(cx).active() else {
        return;
    };
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| drop(connections.open(connection, cx)));
    let done = move |name: String, window: &mut Window, cx: &mut App| {
        let kept = Kept {
            name: Some(name),
            ..Kept::new(Contents::default())
        };
        open_kept(connection, kept, window, cx);
    };
    ui::ask_text("Name of the new diagram", "", "Create", done, window, cx);
}

fn open_table(connection: Uuid, table: ObjectName, window: &mut Window, cx: &mut App) {
    table_data::open(connection, table, Default::default(), window, cx);
}
