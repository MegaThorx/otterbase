//! Export, import, backups, and test data.

mod backup;
mod export;
mod generate;
mod import;
mod panel;
pub mod parts;
pub mod run;

use gpui_kit::{App, Window};
use otterbase_core::{
    catalog::{Catalog, ObjectKind, ObjectName, RelationKind},
    driver,
    transfer::Source,
};
use uuid::Uuid;

use crate::{
    features::{object, object_tree, query::QueryEditor, table_data::TableData},
    registry::{Command, Menu, Place, Registry, TreeAction, TreeNode},
    shell,
    state::State,
};

pub fn register(registry: &mut Registry) {
    registry.tool::<panel::Transfers>();
    registry.tree_action(TreeAction::new(
        "Export…",
        "5 transfer",
        can_export,
        |node, window, cx| {
            if let Some((connection, tables)) = tables_of(node, cx) {
                export::show(connection, export::Subject::Tables(tables), window, cx);
            }
        },
    ));
    registry.tree_action(
        TreeAction::new(
            "Import…",
            "5 transfer",
            |node, _| import_target(node).is_some(),
            |node, window, cx| {
                if let Some((connection, schema, table)) = import_target(node) {
                    import::show(connection, schema, table, window, cx);
                }
            },
        )
        .rare(),
    );
    registry.tree_action(
        TreeAction::new(
            "Fill with test data…",
            "5 transfer",
            |node, _| table_to_fill(node).is_some(),
            |node, window, cx| {
                if let Some((connection, table)) = table_to_fill(node) {
                    generate::show(connection, table, window, cx);
                }
            },
        )
        .rare(),
    );
    registry.tree_action(TreeAction::new(
        "Back up…",
        "6 backup",
        can_back_up,
        back_up,
    ));
    registry.tree_action(
        TreeAction::new(
            "Restore…",
            "6 backup",
            |node, cx| is_whole(node) && can_back_up(node, cx),
            |node, window, cx| {
                if let Some(connection) = database_of(node, cx) {
                    backup::restore(connection, window, cx);
                }
            },
        )
        .rare(),
    );
    registry.command(
        Command::new("transfer.export", "Export…", export_current)
            .menu(Menu::Data, "1 transfer")
            .shortcut("secondary-alt-x")
            .place(Place::new("With rows or a table", |cx| {
                has_rows(cx) || object::any_current(cx).is_some_and(|node| can_export(&node, cx))
            })),
    );
    registry.command(
        Command::new("transfer.import", "Import…", |window, cx| {
            let node = object::any_current(cx);
            let open = open_table(cx).map(|(id, name)| (id, name.schema.clone(), Some(name)));
            let target = open.or_else(|| node.as_ref().and_then(import_target));
            let front = || {
                let connection = front_connection(cx)?;
                Some((connection, usual_schema(connection, cx), None))
            };
            if let Some((connection, schema, table)) = target.or_else(front) {
                import::show(connection, schema, table, window, cx);
            }
        })
        .menu(Menu::Data, "1 transfer")
        .shortcut("secondary-alt-i")
        .place(Place::new("With a connection", |cx| {
            front_connection(cx).is_some()
        })),
    );
    registry.command(
        Command::new(
            "transfer.generate",
            "Fill the table with test data…",
            |window, cx| {
                let node = object::any_current(cx);
                let table = node.as_ref().and_then(table_to_fill);
                if let Some((connection, table)) = open_table(cx).or(table) {
                    generate::show(connection, table, window, cx);
                }
            },
        )
        .menu(Menu::Data, "1 transfer")
        .place(Place::new("With a table", |cx| {
            let node = object::any_current(cx);
            open_table(cx).is_some() || node.as_ref().and_then(table_to_fill).is_some()
        })),
    );
    registry.command(
        Command::new(
            "transfer.backup",
            "Back up the database…",
            |window, cx| {
                if let Some(connection) = front_connection(cx) {
                    backup::show(connection, None, None, window, cx);
                }
            },
        )
        .menu(Menu::Connection, "8 backup")
        .place(Place::new("With a database that can be backed up", |cx| {
            front_connection(cx).is_some_and(|id| has_tools(id, cx))
        })),
    );
    registry.command(
        Command::new("transfer.restore", "Restore a backup…", |window, cx| {
            if let Some(connection) = front_connection(cx) {
                backup::restore(connection, window, cx);
            }
        })
        .menu(Menu::Connection, "8 backup")
        .place(Place::new("With a database that can be backed up", |cx| {
            front_connection(cx).is_some_and(|id| has_tools(id, cx))
        })),
    );
}

/// The schema that is meant when nobody names one, or nothing.
fn usual_schema(connection: Uuid, cx: &App) -> String {
    let connections = State::global(cx).connections.read(cx);
    let params = connections
        .profile(connection)
        .map(|profile| &profile.params);
    let schema = params.and_then(|params| {
        let driver = driver::by_id(&params.driver)?;
        driver.default_schema(params)
    });
    schema.unwrap_or_default()
}

/// The schema of an object or the object itself, if it is a schema.
fn schema_of(node: &TreeNode) -> Option<(Uuid, &str)> {
    let TreeNode::Object { connection, object } = node else {
        return None;
    };
    let is_in_one = object.kind == ObjectKind::Schema || object.kind.is_in_schema();
    is_in_one.then_some((*connection, object.name.schema.as_str()))
}

fn table_of(node: &TreeNode) -> Option<(Uuid, &ObjectName, RelationKind)> {
    match node {
        TreeNode::Object { connection, object } => match object.kind {
            ObjectKind::Relation(kind) => Some((*connection, &object.name, kind)),
            _ => None,
        },
        _ => None,
    }
}

fn can_export(node: &TreeNode, _: &App) -> bool {
    let is_schema = matches!(node, TreeNode::Object { object, .. }
        if object.kind == ObjectKind::Schema);
    is_schema || table_of(node).is_some()
}

/// The table or schema that rows go to.
fn import_target(node: &TreeNode) -> Option<(Uuid, String, Option<ObjectName>)> {
    let (connection, schema) = schema_of(node)?;
    match node {
        TreeNode::Object { object, .. } if object.kind == ObjectKind::Schema => {
            Some((connection, schema.to_owned(), None))
        }
        _ => {
            let (_, table, kind) = table_of(node)?;
            let takes_rows = !matches!(kind, RelationKind::View | RelationKind::MaterializedView);
            takes_rows.then(|| (connection, schema.to_owned(), Some(table.clone())))
        }
    }
}

/// A table that takes rows.
fn table_to_fill(node: &TreeNode) -> Option<(Uuid, ObjectName)> {
    let (connection, _, table) = import_target(node)?;
    Some((connection, table?))
}

/// The table in the tab in front.
fn open_table(cx: &App) -> Option<(Uuid, ObjectName)> {
    let table = shell::active::<TableData>(cx)?;
    let table = table.read(cx);
    let connection = crate::registry::Document::connection(table)?;
    let catalog = State::global(cx).catalogs.read(cx).catalog(connection);
    let name = table.table().clone();
    let kind = catalog.and_then(|catalog| Some(catalog.relation(&name)?.kind));
    let is_view = matches!(
        kind,
        Some(RelationKind::View | RelationKind::MaterializedView)
    );
    (!is_view).then_some((connection, name))
}

fn has_tools(connection: Uuid, cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    let profile = connections.profile(connection);
    let driver = profile.and_then(|profile| driver::by_id(&profile.params.driver));
    driver.is_some_and(|driver| driver.backup_tools().is_some())
}

/// A row that stands for a whole database.
fn is_whole(node: &TreeNode) -> bool {
    match node {
        TreeNode::Connection(_) => true,
        TreeNode::Object { object, .. } => object.kind == ObjectKind::Database,
        TreeNode::Folder(_) => false,
    }
}

fn can_back_up(node: &TreeNode, cx: &App) -> bool {
    let is_schema = matches!(node, TreeNode::Object { object, .. }
        if object.kind == ObjectKind::Schema);
    (is_whole(node) || is_schema || table_to_fill(node).is_some())
        && has_tools(node.connection(), cx)
}

/// The connection to the database of a row.
fn database_of(node: &TreeNode, cx: &mut App) -> Option<Uuid> {
    match node {
        TreeNode::Object { object, .. } if object.kind == ObjectKind::Database => {
            object_tree::database(node, cx)
        }
        TreeNode::Folder(_) => None,
        node => Some(node.connection()),
    }
}

fn back_up(node: &TreeNode, window: &mut Window, cx: &mut App) {
    let schema = match node {
        TreeNode::Object { object, .. } if object.kind == ObjectKind::Schema => {
            Some(object.name.schema.clone())
        }
        _ => None,
    };
    let table = table_to_fill(node).map(|(_, table)| table);
    if let Some(connection) = database_of(node, cx) {
        backup::show(connection, schema, table, window, cx);
    }
}

/// The connection of the tab in front, or the one chosen last.
fn front_connection(cx: &App) -> Option<Uuid> {
    let node = object::any_current(cx).filter(|node| !matches!(node, TreeNode::Folder(_)));
    let selected = node.map(|node| node.connection());
    selected.or_else(|| State::global(cx).connections.read(cx).active())
}

/// Every table of the user's that takes rows.
fn tables(catalog: &Catalog) -> Vec<ObjectName> {
    let schemas = catalog.schemas.iter().filter(|schema| !schema.system);
    let tables = schemas.flat_map(|schema| {
        let relations = schema.relations.iter();
        let tables = relations.filter(|relation| {
            relation.extension.is_none()
                && !matches!(
                    relation.kind,
                    RelationKind::View | RelationKind::MaterializedView
                )
        });
        tables.map(|table| ObjectName::new(&schema.name, &table.name))
    });
    tables.collect()
}

fn names(catalog: &Catalog, schema: &str) -> Vec<ObjectName> {
    let relations = catalog.schema(schema).map(|schema| &schema.relations);
    let relations = relations.into_iter().flatten();
    relations
        .filter(|relation| relation.extension.is_none())
        .map(|relation| ObjectName::new(schema, &relation.name))
        .collect()
}

/// All of the schema, with those ticked that the row stands for.
fn tables_of(node: &TreeNode, cx: &App) -> Option<(Uuid, Vec<(ObjectName, bool)>)> {
    let (connection, schema) = schema_of(node)?;
    let only = table_of(node).map(|(_, name, _)| name.clone());
    let catalog = State::global(cx).catalogs.read(cx).catalog(connection);
    let mut all = catalog.map_or(Vec::new(), |catalog| names(&catalog, schema));
    if let Some(only) = &only
        && !all.contains(only)
    {
        all.push(only.clone());
    }
    let picked = |name: &ObjectName| only.as_ref().is_none_or(|only| only == name);
    let tables = all.into_iter().map(|name| (name.clone(), picked(&name)));
    Some((connection, tables.collect()))
}

fn has_rows(cx: &App) -> bool {
    if let Some(query) = shell::active::<QueryEditor>(cx) {
        return query.read(cx).outcome.read(cx).on_show().is_some();
    }
    shell::active::<TableData>(cx).is_some()
}

/// The rows of the tab in front, or else what is selected in the tree.
fn export_current(window: &mut Window, cx: &mut App) {
    if let Some(table) = shell::active::<TableData>(cx) {
        let table = table.read(cx);
        let Some(connection) = crate::registry::Document::connection(table) else {
            return;
        };
        let subject = export::Subject::Rows {
            title: table.table().name.clone().into(),
            source: table.source(),
            loaded: table.results.read(cx).grid.read(cx).loaded_rows(cx),
        };
        return export::show(connection, subject, window, cx);
    }
    if let Some(query) = shell::active::<QueryEditor>(cx) {
        let connection = crate::registry::Document::connection(query.read(cx));
        let current = query.read(cx).outcome.read(cx).on_show();
        if let (Some(connection), Some((title, sql, view))) = (connection, current) {
            let loaded = view.read(cx).grid.read(cx).loaded_rows(cx);
            let target = loaded.as_ref().map(|rows| rows.target.name.clone());
            let table = target.filter(|table| !table.name.is_empty());
            let name = match &table {
                Some(table) => table.name.clone(),
                None => "result".into(),
            };
            let subject = export::Subject::Rows {
                title: match &table {
                    Some(_) => title,
                    None => "result".into(),
                },
                source: Source::Query {
                    sql: sql.to_string(),
                    name,
                    table,
                },
                loaded,
            };
            return export::show(connection, subject, window, cx);
        }
    }
    if let Some((connection, tables)) =
        object::any_current(cx).and_then(|node| tables_of(&node, cx))
    {
        export::show(connection, export::Subject::Tables(tables), window, cx);
    }
}
