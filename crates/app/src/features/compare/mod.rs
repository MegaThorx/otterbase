//! Compares schemas and rows, makes one side like the other, and copies
//! tables between databases.

mod copy;
mod dialogs;
mod list;
mod load;
mod rows;
mod schemas;
mod side;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use gpui_kit::{App, Window};
use otterbase_core::{
    catalog::{ObjectKind, ObjectName, RelationKind},
    compare::TakeSnapshot,
    transfer::Job,
};
use uuid::Uuid;

use self::{
    dialogs::{AskFile, ask_file},
    side::Chosen,
};
use crate::{
    features::{object, object_tree, transfer::run},
    registry::{Command, Document, Menu, Place, Registry, TreeAction, TreeNode},
    shell,
    state::State,
    ui,
};

pub fn register(registry: &mut Registry) {
    registry.document::<schemas::SchemasPage>();
    registry.document::<rows::RowsPage>();
    registry.document::<copy::CopyPage>();
    registry.command(
        Command::new(
            "compare.schemas",
            "Compare schemas",
            |window, cx| match current(cx).filter(is_whole) {
                Some(node) => compare_schemas(&node, window, cx),
                None => match unused::<schemas::SchemasPage>(cx) {
                    Some(node) => compare_schemas(&node, window, cx),
                    None => shell::show_single::<schemas::SchemasPage>(window, cx),
                },
            },
        )
        .menu(Menu::Data, "3 compare"),
    );
    registry.command(
        Command::new(
            "compare.rows",
            "Compare rows of tables",
            |window, cx| match current(cx).filter(has_tables) {
                Some(node) => compare_rows(&node, window, cx),
                None => match unused::<rows::RowsPage>(cx) {
                    Some(node) => compare_rows(&node, window, cx),
                    None => shell::show_single::<rows::RowsPage>(window, cx),
                },
            },
        )
        .menu(Menu::Data, "3 compare"),
    );
    registry.command(
        Command::new(
            "compare.copy",
            "Copy tables to another database",
            |window, cx| match current(cx).filter(has_tables) {
                Some(node) => copy_tables(&node, window, cx),
                None => match unused::<copy::CopyPage>(cx) {
                    Some(node) => copy_tables(&node, window, cx),
                    None => shell::show_single::<copy::CopyPage>(window, cx),
                },
            },
        )
        .menu(Menu::Data, "3 compare"),
    );
    registry.command(
        Command::new(
            "compare.snapshot",
            "Save a snapshot of the definitions…",
            |window, cx| {
                if let Some(node) = current(cx).filter(is_whole) {
                    take_snapshot(&node, window, cx);
                } else if let Some(id) = active(cx) {
                    take_snapshot(&TreeNode::Connection(id), window, cx);
                }
            },
        )
        .menu(Menu::Data, "3 compare")
        .place(Place::new("With a connection", |cx| {
            active(cx).is_some() || current(cx).as_ref().is_some_and(is_whole)
        })),
    );
    let group = "6 compare";
    registry.tree_action(TreeAction::new(
        "Compare definitions with…",
        group,
        |node, _| is_whole(node),
        compare_schemas,
    ));
    registry.tree_action(TreeAction::new(
        "Compare rows with…",
        group,
        |node, _| has_tables(node),
        compare_rows,
    ));
    registry.tree_action(TreeAction::new(
        "Copy to another database…",
        group,
        |node, _| has_tables(node),
        copy_tables,
    ));
    registry.tree_action(TreeAction::new(
        "Save a snapshot of the definitions…",
        group,
        |node, _| is_whole(node),
        take_snapshot,
    ));
}

fn active(cx: &App) -> Option<Uuid> {
    State::global(cx).connections.read(cx).active()
}

/// The connection in use, to start with, unless the page is open already.
fn unused<T: Document>(cx: &App) -> Option<TreeNode> {
    let is_open = shell::find::<T>(cx, |_| true).is_some();
    active(cx).filter(|_| !is_open).map(TreeNode::Connection)
}

fn current(cx: &App) -> Option<TreeNode> {
    object::any_current(cx)
}

/// A database, or a schema of one.
fn is_whole(node: &TreeNode) -> bool {
    match node {
        TreeNode::Connection(_) => true,
        TreeNode::Object { object, .. } => {
            matches!(object.kind, ObjectKind::Schema | ObjectKind::Database)
        }
        TreeNode::Folder(_) | TreeNode::Group { .. } => false,
    }
}

fn table_of(node: &TreeNode) -> Option<&ObjectName> {
    match node {
        TreeNode::Object { object, .. } => matches!(
            object.kind,
            ObjectKind::Relation(RelationKind::Table | RelationKind::PartitionedTable)
        )
        .then_some(&object.name),
        _ => None,
    }
}

/// A table, or a schema with some.
fn has_tables(node: &TreeNode) -> bool {
    let is_schema = matches!(node, TreeNode::Object { object, .. }
        if object.kind == ObjectKind::Schema);
    is_schema || table_of(node).is_some()
}

/// The side that a row of the tree stands for.
fn chosen(node: &TreeNode, cx: &mut App) -> Option<Chosen> {
    match node {
        TreeNode::Object { object, .. } if object.kind == ObjectKind::Database => {
            Some(Chosen::on(object_tree::database(node, cx)?, None))
        }
        TreeNode::Object { connection, object } => {
            Some(Chosen::on(*connection, Some(object.name.schema.clone())))
        }
        TreeNode::Connection(connection) => Some(Chosen::on(*connection, None)),
        TreeNode::Folder(_) | TreeNode::Group { .. } => None,
    }
}

fn compare_schemas(node: &TreeNode, window: &mut Window, cx: &mut App) {
    if let Some(now) = chosen(node, cx) {
        let kept = schemas::Kept::new(now, Chosen::default());
        shell::open::<schemas::SchemasPage>(kept.saved(), window, cx);
    }
}

fn compare_rows(node: &TreeNode, window: &mut Window, cx: &mut App) {
    if let Some(now) = chosen(node, cx) {
        let only = table_of(node).cloned().into_iter().collect();
        let kept = rows::Kept::new(now, Chosen::default(), only);
        shell::open::<rows::RowsPage>(kept.saved(), window, cx);
    }
}

fn copy_tables(node: &TreeNode, window: &mut Window, cx: &mut App) {
    if let Some(from) = chosen(node, cx) {
        let on = table_of(node).cloned().into_iter().collect();
        let kept = copy::Kept::new(from, Chosen::default(), on);
        shell::open::<copy::CopyPage>(kept.saved(), window, cx);
    }
}

fn take_snapshot(node: &TreeNode, window: &mut Window, cx: &mut App) {
    let Some(what) = chosen(node, cx) else { return };
    let Some(connection) = what.connection else {
        return;
    };
    let name = match &what.schema {
        Some(schema) => schema.clone(),
        None => side::connection_name(connection, cx),
    };
    let safe = |c: char| match c.is_alphanumeric() || "-_".contains(c) {
        true => c,
        false => '-',
    };
    let name: String = name.chars().map(safe).collect();
    let schemas: Vec<_> = what.schema.into_iter().collect();
    let ask = AskFile {
        title: "Save a snapshot".into(),
        name: format!("{name}-{}.json", ui::today()),
        note: "A file with all definitions but no rows, to compare with later or elsewhere.",
        extra: None,
        can_repeat: true,
        save: Rc::new(move |saving, cx| {
            let job = Job::Snapshot(TakeSnapshot {
                path: saving.path,
                if_exists: saving.if_exists,
                schemas: schemas.clone(),
            });
            run::run("Save a snapshot", connection, job, None, cx);
        }),
    };
    ask_file(ask, window, cx);
}
