//! Relations that only Otterbase knows, and which database they belong to.

use std::{collections::HashMap, sync::Arc};

use gpui_kit::{App, Context, EventEmitter};
use otterbase_core::catalog::{Catalog, VirtualKey};
use otterbase_store::{Place, Store};
use uuid::Uuid;

use super::{State, notices};

/// The virtual foreign keys of all connections. Whatever looks at relations
/// asks for [`keys`](Self::keys), or for a [`linked`] catalog.
pub struct Links {
    store: Store,
    known: HashMap<Place, Arc<Vec<VirtualKey>>>,
    /// The last catalog that was made, for a connection.
    linked: HashMap<Uuid, Linked>,
}

struct Linked {
    real: Arc<Catalog>,
    keys: Arc<Vec<VirtualKey>>,
    catalog: Arc<Catalog>,
}

pub enum LinksEvent {
    /// The keys of this database are different.
    Changed(Place),
}

impl EventEmitter<LinksEvent> for Links {}

impl Links {
    pub(super) fn new(store: Store) -> Self {
        Self {
            store,
            known: HashMap::new(),
            linked: HashMap::new(),
        }
    }

    /// Takes over what was saved, at start.
    pub fn load(&mut self, saved: Vec<(Place, Vec<VirtualKey>)>) {
        let saved = saved.into_iter();
        self.known = saved.map(|(place, keys)| (place, Arc::new(keys))).collect();
    }

    pub fn keys(&self, place: &Place) -> Arc<Vec<VirtualKey>> {
        self.known.get(place).cloned().unwrap_or_default()
    }

    pub fn add(&mut self, place: &Place, new: Vec<VirtualKey>, cx: &mut Context<Self>) {
        self.change(place, cx, |keys| {
            for key in new {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            keys.sort();
        });
    }

    pub fn remove(&mut self, place: &Place, key: &VirtualKey, cx: &mut Context<Self>) {
        self.change(place, cx, |keys| keys.retain(|other| other != key));
    }

    fn change(
        &mut self,
        place: &Place,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Vec<VirtualKey>),
    ) {
        let old = self.keys(place);
        let mut keys = (*old).clone();
        change(&mut keys);
        if keys == *old {
            return;
        }
        let saved = self.store.diagrams().save_virtual_keys(place, &keys);
        cx.spawn(async move |_, cx| {
            if let Err(error) = saved.recv().await {
                cx.update(|cx| {
                    notices::error("The virtual key can't be saved", error.to_string(), cx);
                });
            }
        })
        .detach();
        self.known.insert(place.clone(), Arc::new(keys));
        cx.emit(LinksEvent::Changed(place.clone()));
        cx.notify();
    }
}

/// Where diagrams and virtual keys of a connection are kept.
pub fn place(connection: Uuid, cx: &App) -> Option<Place> {
    let connections = State::global(cx).connections.read(cx);
    let params = &connections.profile(connection)?.params;
    let driver = otterbase_core::driver::by_id(&params.driver);
    let sees_all = driver.is_some_and(|driver| driver.shows_all_databases());
    Some(Place {
        connection: connections.base(connection),
        database: match sees_all {
            true => String::new(),
            false => params.database.clone(),
        },
    })
}

pub fn keys(connection: Uuid, cx: &App) -> Arc<Vec<VirtualKey>> {
    let place = place(connection, cx);
    let links = State::global(cx).links.read(cx);
    place.map_or_else(Arc::default, |place| links.keys(&place))
}

/// What is known about a connection, with virtual keys among the real ones.
/// Only for looking at: never write DDL from it.
pub fn linked(connection: Uuid, cx: &mut App) -> Option<Arc<Catalog>> {
    let links = State::global(cx).links.clone();
    let Some(real) = State::global(cx).catalogs.read(cx).catalog(connection) else {
        links.update(cx, |links, _| links.linked.remove(&connection));
        return None;
    };
    let keys = keys(connection, cx);
    if keys.is_empty() {
        return Some(real);
    }
    links.update(cx, |links, _| {
        let known = links.linked.get(&connection);
        if let Some(known) = known
            && Arc::ptr_eq(&known.real, &real)
            && Arc::ptr_eq(&known.keys, &keys)
        {
            return Some(known.catalog.clone());
        }
        let catalog = Arc::new(real.with_virtual_keys(&keys));
        let linked = Linked {
            real,
            keys,
            catalog: catalog.clone(),
        };
        links.linked.insert(connection, linked);
        Some(catalog)
    })
}
