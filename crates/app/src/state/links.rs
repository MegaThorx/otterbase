//! Relations that only Otterbase knows, and which database they belong to.

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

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
    /// The last one that was asked for, for each connection.
    linked: HashMap<Uuid, Linked>,
}

/// A catalog with virtual keys among the real ones, made when it is first
/// needed.
#[derive(Clone)]
pub struct Linked {
    real: Arc<Catalog>,
    keys: Arc<Vec<VirtualKey>>,
    made: Arc<OnceLock<Arc<Catalog>>>,
}

impl Linked {
    /// Only for looking at: never write DDL from it. The first time takes a
    /// while with many tables, so ask for it on another thread.
    pub fn catalog(&self) -> &Arc<Catalog> {
        if self.keys.is_empty() {
            return &self.real;
        }
        let make = || Arc::new(self.real.with_virtual_keys(&self.keys));
        self.made.get_or_init(make)
    }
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
pub fn linked(connection: Uuid, cx: &mut App) -> Option<Linked> {
    let links = State::global(cx).links.clone();
    let Some(real) = State::global(cx).catalogs.read(cx).catalog(connection) else {
        links.update(cx, |links, _| links.linked.remove(&connection));
        return None;
    };
    let keys = keys(connection, cx);
    links.update(cx, |links, _| {
        let known = links.linked.get(&connection);
        if let Some(known) = known
            && Arc::ptr_eq(&known.real, &real)
            && Arc::ptr_eq(&known.keys, &keys)
        {
            return Some(known.clone());
        }
        let linked = Linked {
            real,
            keys,
            made: Arc::default(),
        };
        links.linked.insert(connection, linked.clone());
        Some(linked)
    })
}
