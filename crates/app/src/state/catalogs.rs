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
}

struct Reading {
    id: u64,
    what: Introspect,
    _work: Task<()>,
}

pub enum CatalogEvent {
    /// There is a new snapshot, or reading one started or stopped.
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

    /// Reads parts of a catalog again.
    pub fn read(&mut self, connection: Uuid, what: Introspect, cx: &mut Context<Self>) {
        let open = self.connections.read(cx).connection(connection);
        let (Some(open), Some(known)) = (open, self.known.get_mut(&connection)) else {
            return;
        };
        if known.reading.iter().any(|reading| reading.what == what) {
            return;
        }
        let id = known
            .reading
            .iter()
            .map(|other| other.id + 1)
            .max()
            .unwrap_or(0);
        let pending = open.introspect(what.clone());
        let work = cx.spawn(async move |this, cx| {
            let result = pending.recv().await;
            let _ = this.update(cx, |this, cx| {
                if let Some(known) = this.known.get_mut(&connection) {
                    known.reading.retain(|reading| reading.id != id);
                }
                match result {
                    Ok(Ok(catalog)) => this.put(connection, catalog, cx),
                    Ok(Err(error)) => {
                        notices::error("The list of objects can't be read", error.message, cx);
                    }
                    // Its connection was closed.
                    Err(_) => {}
                }
                cx.emit(CatalogEvent::Changed(connection));
            });
        });
        known.reading.push(Reading {
            id,
            what,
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
