//! What is known about the contents of each open connection.

use std::{collections::HashMap, sync::Arc};

use gpui_kit::{AppContext as _, Context, Entity, EventEmitter, Subscription, Task};
use otterbase_core::catalog::{Catalog, Introspect, Schemas};
use uuid::Uuid;

use super::{
    connections::{Connections, ConnectionsEvent},
    notices,
};

/// Reads catalogs in the background and keeps the latest snapshot of each.
/// Snapshots never change, so hold on to one for as long as you like, also on
/// other threads.
pub struct Catalogs {
    connections: Entity<Connections>,
    known: HashMap<Uuid, Known>,
    _changes: Subscription,
}

#[derive(Default)]
struct Known {
    catalog: Arc<Catalog>,
    reading: Vec<Reading>,
    /// How many reads have started, and the last of them that has arrived.
    started: u64,
    arrived: u64,
}

struct Reading {
    id: u64,
    what: Introspect,
    /// Somebody asked for the same after this had started, so it may have
    /// looked too early.
    once_more: bool,
    _work: Task<()>,
}

pub enum CatalogEvent {
    /// There is a new snapshot, or reading one started or stopped.
    #[allow(dead_code, reason = "so far, everyone looks at all connections")]
    Changed(Uuid),
}

impl EventEmitter<CatalogEvent> for Catalogs {}

impl Catalogs {
    pub(super) fn new(connections: &Entity<Connections>, cx: &mut Context<Self>) -> Self {
        let changes = cx.subscribe(connections, |this, _, event, cx| match event {
            ConnectionsEvent::Opened(id) => {
                this.known.insert(*id, Known::default());
                this.read(*id, Introspect::default(), cx);
            }
            ConnectionsEvent::Closed { id, .. } => {
                if let Some(known) = this.known.remove(id) {
                    cx.background_spawn(async move { drop(known.catalog) })
                        .detach();
                }
                cx.emit(CatalogEvent::Changed(*id));
            }
            ConnectionsEvent::Outside { id, tables, .. } => {
                if *tables {
                    this.read_again(*id, cx);
                }
            }
            ConnectionsEvent::Changed | ConnectionsEvent::Failed(..) => {}
        });
        Self {
            connections: connections.clone(),
            known: HashMap::new(),
            _changes: changes,
        }
    }

    /// The latest snapshot. Schemas nobody asked for yet have `loaded` unset.
    /// `None` if the connection isn't open.
    pub fn catalog(&self, connection: Uuid) -> Option<Arc<Catalog>> {
        Some(self.known.get(&connection)?.catalog.clone())
    }

    /// Whether the contents of this schema are being read right now.
    pub fn is_reading_schema(&self, connection: Uuid, schema: &str) -> bool {
        let Some(known) = self.known.get(&connection) else {
            return false;
        };
        let is_users = known.catalog.schema(schema).is_some_and(|s| !s.system);
        known
            .reading
            .iter()
            .any(|reading| match &reading.what.schemas {
                Schemas::Named(names) => names.iter().any(|name| name == schema),
                Schemas::User => is_users,
                Schemas::None => false,
            })
    }

    /// Whether databases, roles, and the like are being read right now.
    pub fn is_reading_server(&self, connection: Uuid) -> bool {
        let known = self.known.get(&connection);
        known.is_some_and(|known| known.reading.iter().any(|r| r.what.server_objects))
    }

    /// Reads databases, roles, and the like unless that has been done.
    pub fn want_server(&mut self, connection: Uuid, cx: &mut Context<Self>) {
        let known = self.known.get(&connection);
        if known.is_some_and(|known| known.catalog.server.is_none())
            && !self.is_reading_server(connection)
        {
            let what = Introspect {
                server_objects: true,
                ..Introspect::default()
            };
            self.read(connection, what, cx);
        }
    }

    /// Reads all schemas of the user's that haven't been read yet, to search
    /// in them.
    pub fn want_all(&mut self, connection: Uuid, cx: &mut Context<Self>) {
        let Some(known) = self.known.get(&connection) else {
            return;
        };
        let missing = known.catalog.schemas.iter();
        let missing = missing.filter(|schema| {
            !schema.system && !schema.loaded && !self.is_reading_schema(connection, &schema.name)
        });
        let missing: Vec<_> = missing.map(|schema| schema.name.clone()).collect();
        if !missing.is_empty() {
            let what = Introspect {
                schemas: Schemas::Named(missing),
                ..Introspect::default()
            };
            self.read(connection, what, cx);
        }
    }

    /// Reads everything again that was read before.
    fn read_again(&mut self, connection: Uuid, cx: &mut Context<Self>) {
        let Some(known) = self.known.get(&connection) else {
            return;
        };
        let loaded = known.catalog.schemas.iter().filter(|schema| schema.loaded);
        let loaded: Vec<_> = loaded.map(|schema| schema.name.clone()).collect();
        if !loaded.is_empty() {
            let what = Introspect {
                schemas: Schemas::Named(loaded),
                ..Introspect::default()
            };
            self.read(connection, what, cx);
        }
    }

    /// Whether anything about this connection is being read.
    pub fn is_reading(&self, connection: Uuid) -> bool {
        let known = self.known.get(&connection);
        known.is_some_and(|known| !known.reading.is_empty())
    }

    /// Reads a schema unless that has been done or is being done.
    pub fn want_schema(&mut self, connection: Uuid, schema: &str, cx: &mut Context<Self>) {
        let Some(known) = self.known.get(&connection) else {
            return;
        };
        let loaded = known.catalog.schema(schema).is_some_and(|s| s.loaded);
        if !loaded && !self.is_reading_schema(connection, schema) {
            self.read(connection, Introspect::schema(schema), cx);
        }
    }

    /// Reads parts of a catalog again. What is there afterwards was read after
    /// this call.
    pub fn read(&mut self, connection: Uuid, what: Introspect, cx: &mut Context<Self>) {
        let open = self.connections.read(cx).connection(connection);
        let (Some(open), Some(known)) = (open, self.known.get_mut(&connection)) else {
            return;
        };
        if let Some(same) = known.reading.iter_mut().find(|one| one.what == what) {
            same.once_more = true;
            return;
        }
        known.started += 1;
        let id = known.started;
        let (pending, again) = (open.introspect(what.clone()), what.clone());
        let work = cx.spawn(async move |this, cx| {
            let result = pending.recv().await;
            let _ = this.update(cx, |this, cx| {
                let (mut is_overtaken, mut once_more) = (false, false);
                if let Some(known) = this.known.get_mut(&connection) {
                    let own = known.reading.iter().position(|one| one.id == id);
                    once_more = own.is_some_and(|ix| known.reading.remove(ix).once_more);
                    if matches!(result, Ok(Ok(_))) {
                        is_overtaken = id < known.arrived;
                        known.arrived = known.arrived.max(id);
                    }
                }
                if is_overtaken {
                    // One that started later is already there, and this could
                    // take away what it has found.
                    return this.read(connection, again, cx);
                }
                let is_open = result.is_ok();
                match result {
                    Ok(Ok(catalog)) => this.put(connection, catalog, cx),
                    Ok(Err(error)) => {
                        notices::error("The list of objects can't be read", error.message, cx);
                    }
                    // Its connection was closed.
                    Err(_) => {}
                }
                if once_more && is_open {
                    this.read(connection, again, cx);
                }
                cx.emit(CatalogEvent::Changed(connection));
            });
        });
        known.reading.push(Reading {
            id,
            what,
            once_more: false,
            _work: work,
        });
        cx.emit(CatalogEvent::Changed(connection));
    }

    /// Adds a snapshot somebody else read, for example a job.
    pub fn put(&mut self, connection: Uuid, newer: Catalog, cx: &mut Context<Self>) {
        let Some(known) = self.known.get_mut(&connection) else {
            return;
        };
        let merged = Arc::new(known.catalog.merge(newer));
        let old = std::mem::replace(&mut known.catalog, merged);
        // Freeing thousands of tables takes a moment.
        cx.background_spawn(async move { drop(old) }).detach();
        cx.emit(CatalogEvent::Changed(connection));
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use otterbase_core::catalog::Introspect;
    use otterbase_store::Store;

    use crate::{
        state::State,
        tests::{TestApp, connect},
    };

    #[gpui_kit::test]
    fn reads_again_if_asked_while_reading(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let Some(id) = connect(&mut app) else { return };
        let catalogs = app.update(|_, cx| State::global(cx).catalogs.clone());
        app.wait(|_, cx| !catalogs.read(cx).is_reading(id));
        let before = app.update(|_, cx| {
            catalogs.update(cx, |all, cx| {
                let before = all.known[&id].started;
                for _ in 0..3 {
                    all.read(id, Introspect::schema("public"), cx);
                }
                before
            })
        });
        app.wait(|_, cx| !catalogs.read(cx).is_reading(id));
        // Once more is enough for all who asked meanwhile.
        app.update(|_, cx| assert_eq!(catalogs.read(cx).known[&id].started, before + 2));
    }
}
