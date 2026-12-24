//! Reads everything about a database again, as a job.

use gpui_kit::{App, Window};
use otterbase_core::catalog::{Introspect, Schemas};
use uuid::Uuid;

use crate::{
    registry::{Command, Menu, Place, Registry, TreeAction, TreeNode},
    state::{State, jobs},
    ui::count,
};

pub fn register(registry: &mut Registry) {
    registry.command(
        Command::new("catalog.refresh", "Refresh objects", refresh_active)
            .menu(Menu::Connection, "3 objects")
            .shortcut("f5")
            .place(Place::new("With a connection", |cx| active(cx).is_some())),
    );
    registry.tree_action(TreeAction::new(
        "Refresh objects",
        "2 view",
        |node, cx| matches!(node, TreeNode::Connection(id) if is_open(*id, cx)),
        |node, _, cx| refresh(node.connection(), cx),
    ));
}

fn is_open(connection: Uuid, cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    connections.connection(connection).is_some()
}

/// The active connection, if it is open.
fn active(cx: &App) -> Option<Uuid> {
    let active = State::global(cx).connections.read(cx).active();
    active.filter(|id| is_open(*id, cx))
}

fn refresh_active(_: &mut Window, cx: &mut App) {
    if let Some(id) = active(cx) {
        refresh(id, cx);
    }
}

fn refresh(id: Uuid, cx: &mut App) {
    let state = State::global(cx);
    let Some(connection) = state.connections.read(cx).connection(id).cloned() else {
        return;
    };
    let catalogs = state.catalogs.clone();
    jobs::start("Reading objects", cx, async move |job, cx| {
        let names = connection.introspect(Introspect::default());
        let Ok(names) = names.recv().await else {
            return Ok(());
        };
        let names = names?;
        let schemas: Vec<_> = names
            .schemas
            .iter()
            .filter(|s| !s.system)
            .cloned()
            .collect();
        catalogs.update(cx, |catalogs, cx| catalogs.put(id, names, cx));
        let mut objects = 0;
        for (ix, schema) in schemas.iter().enumerate() {
            let done = ix as f32 / schemas.len() as f32;
            job.report(Some(done), schema.name.clone(), cx);
            let pending = connection.introspect(Introspect {
                schemas: Schemas::Named(vec![schema.name.clone()]),
                ..Introspect::default()
            });
            let Ok(catalog) = pending.recv().await else {
                return Ok(());
            };
            let catalog = catalog?;
            objects += catalog
                .schemas
                .iter()
                .map(|s| s.relations.len())
                .sum::<usize>();
            job.report(Some(done), count(objects, "table", "tables"), cx);
            catalogs.update(cx, |catalogs, cx| catalogs.put(id, catalog, cx));
        }
        Ok::<_, otterbase_core::QueryError>(())
    });
}
