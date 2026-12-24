use std::collections::BTreeMap;

use gpui_kit::{App, AsyncApp, Window};
use otterbase_core::{ConnectionProfile, catalog::VirtualKey};
use otterbase_store::{Folder, Place, Reply, StoredDocument};
use serde_json::Value;

use super::layout;
use crate::{
    registry::Registry,
    state::{State, notices, settings::SettingValues},
};

/// What the last run left behind.
#[derive(Default)]
struct Loaded {
    settings: BTreeMap<String, Value>,
    profiles: Vec<ConnectionProfile>,
    folders: Vec<Folder>,
    documents: Vec<StoredDocument>,
    virtual_keys: Vec<(Place, Vec<VirtualKey>)>,
    layout: Option<Value>,
    /// What couldn't be read.
    errors: Vec<String>,
}

/// Brings back what the last run left, then starts the features. The window
/// doesn't wait for the disk. `opened` tells whether the store works at all.
pub fn start(opened: Reply<()>, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let loaded = load(opened, cx).await;
            let _ = cx.update(|window, cx| restore(loaded, window, cx));
        })
        .detach();
}

async fn load(opened: Reply<()>, cx: &mut AsyncApp) -> Loaded {
    let store = cx.update(|cx| State::global(cx).store.clone());
    let mut errors = Vec::new();
    if let Err(error) = opened.recv().await {
        errors.push(format!("Nothing will be remembered. {error}"));
    }
    let settings = store.settings().all();
    let profiles = store.connections().list();
    let folders = store.connections().folders();
    let virtual_keys = store.diagrams().virtual_keys();
    let documents = store.documents().list();
    let layout = store.layouts().get(layout::NAME);
    async fn read<T: Default>(reply: Reply<T>, errors: &mut Vec<String>) -> T {
        reply.recv().await.unwrap_or_else(|error| {
            errors.push(error.to_string());
            T::default()
        })
    }
    Loaded {
        settings: read(settings, &mut errors).await,
        profiles: read(profiles, &mut errors).await,
        folders: read(folders, &mut errors).await,
        virtual_keys: read(virtual_keys, &mut errors).await,
        documents: read(documents, &mut errors).await,
        layout: read(layout, &mut errors).await,
        errors,
    }
}

fn restore(loaded: Loaded, window: &mut Window, cx: &mut App) {
    cx.set_global(SettingValues(loaded.settings));
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| {
        connections.load(loaded.profiles, loaded.folders, cx);
    });
    let links = State::global(cx).links.clone();
    links.update(cx, |links, _| links.load(loaded.virtual_keys));
    layout::restore(loaded.layout, loaded.documents, window, cx);
    for error in loaded.errors {
        notices::error("The local database has a problem", error, cx);
    }
    let starts = Registry::global(cx).starts.clone();
    for start in starts {
        start(window, cx);
    }
}
