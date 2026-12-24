//! The names in all open databases, ready to be searched.

use std::sync::Arc;

use gpui_kit::*;
use otterbase_core::catalog::{Catalog, Found, KindFilter, NameIndex, NameQuery};
use uuid::Uuid;

use crate::state::{State, catalogs::CatalogEvent, connections::ConnectionsEvent};

/// Kept while the app runs, so that opening the search again is instant.
pub struct Names {
    known: Vec<Known>,
    /// Only one at a time. When it is done, whatever changed meanwhile is next.
    building: Option<Task<()>>,
}

#[derive(Clone)]
struct Known {
    connection: Uuid,
    catalog: Arc<Catalog>,
    index: Arc<NameIndex>,
}

/// A name that was found, and where.
#[derive(Clone, Debug)]
pub struct Hit {
    pub connection: Uuid,
    pub found: Found,
}

struct Shared(Entity<Names>);

impl Global for Shared {}

impl Names {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(shared) = cx.try_global::<Shared>() {
            return shared.0.clone();
        }
        let names = cx.new(|cx| {
            let state = State::global(cx);
            let (connections, catalogs) = (state.connections.clone(), state.catalogs.clone());
            cx.subscribe(&catalogs, |this: &mut Self, _, _: &CatalogEvent, cx| {
                this.update(cx);
            })
            .detach();
            cx.subscribe(&connections, |this, _, _: &ConnectionsEvent, cx| {
                this.update(cx);
            })
            .detach();
            Self {
                known: Vec::new(),
                building: None,
            }
        });
        cx.set_global(Shared(names.clone()));
        names
    }

    /// Asks for everything that isn't known yet about the open connections.
    pub fn want_all(&mut self, cx: &mut Context<Self>) {
        let state = State::global(cx);
        let catalogs = state.catalogs.clone();
        let ids: Vec<_> = state
            .connections
            .read(cx)
            .profiles()
            .map(|p| p.id)
            .collect();
        catalogs.update(cx, |catalogs, cx| {
            for id in ids {
                catalogs.want_all(id, cx);
                catalogs.want_server(id, cx);
            }
        });
        self.update(cx);
    }

    /// Whether more names are about to come.
    pub fn is_reading(&self, cx: &App) -> bool {
        let state = State::global(cx);
        let catalogs = state.catalogs.read(cx);
        let mut profiles = state.connections.read(cx).profiles();
        self.building.is_some() || profiles.any(|profile| catalogs.is_reading(profile.id))
    }

    pub fn len(&self) -> usize {
        self.known.iter().map(|known| known.index.len()).sum()
    }

    /// Builds the indexes of catalogs that have changed, off the UI thread.
    fn update(&mut self, cx: &mut Context<Self>) {
        if self.building.is_some() {
            return;
        }
        let state = State::global(cx);
        let catalogs = state.catalogs.read(cx);
        let profiles = state.connections.read(cx).profiles();
        let current: Vec<(Uuid, Arc<Catalog>)> = profiles
            .filter_map(|profile| Some((profile.id, catalogs.catalog(profile.id)?)))
            .collect();
        let is_current = |known: &Known| {
            let mut current = current.iter();
            current.any(|(id, catalog)| {
                *id == known.connection && Arc::ptr_eq(catalog, &known.catalog)
            })
        };
        if self.known.len() == current.len() && self.known.iter().all(is_current) {
            return;
        }
        let old = self.known.clone();
        let build = cx.background_spawn(async move {
            let known = current.into_iter().map(|(connection, catalog)| {
                let same = old.iter().find(|known| {
                    known.connection == connection && Arc::ptr_eq(&known.catalog, &catalog)
                });
                same.cloned().unwrap_or_else(|| Known {
                    connection,
                    index: Arc::new(NameIndex::new(&catalog)),
                    catalog,
                })
            });
            known.collect::<Vec<_>>()
        });
        self.building = Some(cx.spawn(async move |this, cx| {
            let known = build.await;
            let _ = this.update(cx, |this, cx| {
                this.known = known;
                this.building = None;
                cx.notify();
                this.update(cx);
            });
        }));
    }

    /// Searches everywhere, off the UI thread. The connection in front comes
    /// first where names fit equally well.
    pub fn search(
        &self,
        query: NameQuery,
        kinds: KindFilter,
        limit: usize,
        cx: &App,
    ) -> Task<Vec<Hit>> {
        let mut known = self.known.clone();
        let front = State::global(cx).connections.read(cx).active();
        known.sort_by_key(|known| Some(known.connection) != front);
        cx.background_spawn(async move { search(&known, &query, kinds, limit) })
    }
}

fn search(known: &[Known], query: &NameQuery, kinds: KindFilter, limit: usize) -> Vec<Hit> {
    let hits = known.iter().flat_map(|known| {
        let found = known.index.search(query, kinds, limit).into_iter();
        found.map(|found| Hit {
            connection: known.connection,
            found,
        })
    });
    let mut hits: Vec<_> = hits.collect();
    hits.sort_by_key(|hit| std::cmp::Reverse(hit.found.score));
    hits.truncate(limit);
    hits
}
