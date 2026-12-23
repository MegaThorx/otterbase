//! Saved queries and snippets. Those with an abbreviation are also offered
//! while typing.

mod edit;
mod panel;

use std::sync::Arc;

use gpui_kit::{App, Global, Window};
use otterbase_store::Snippet;
use uuid::Uuid;

use crate::{
    features::query::{self, QueryEditor},
    registry::{Command, Menu, Registry},
    shell,
    state::{State, notices},
};

pub fn register(registry: &mut Registry) {
    registry.tool::<panel::SavedQueries>();
    registry.on_start(|_, cx| {
        cx.set_global(Loaded::default());
        reload(cx);
    });
    registry.command(
        Command::new("snippets.save", "Save query…", |window, cx| {
            let Some(editor) = shell::active::<QueryEditor>(cx) else {
                return;
            };
            let sql = editor.read(cx).selection_or_all(cx);
            edit::show(new(sql), window, cx);
        })
        .menu(Menu::Query, "4 saved")
        .shortcut("secondary-alt-s")
        .enabled(|cx| shell::active::<QueryEditor>(cx).is_some()),
    );
}

/// All of them, by folder and name.
#[derive(Default)]
struct Loaded(Arc<Vec<Snippet>>);

impl Global for Loaded {}

fn all(cx: &App) -> Arc<Vec<Snippet>> {
    let loaded = cx.try_global::<Loaded>();
    loaded.map(|loaded| loaded.0.clone()).unwrap_or_default()
}

fn reload(cx: &mut App) {
    let reply = State::global(cx).store.snippets().list();
    cx.spawn(async move |cx| {
        let snippets = reply.recv().await;
        cx.update(|cx| match snippets {
            Ok(snippets) => cx.set_global(Loaded(Arc::new(snippets))),
            Err(error) => {
                notices::error("Saved queries can't be read", error.to_string(), cx);
            }
        });
    })
    .detach();
}

/// What can be typed to insert a snippet.
pub struct Abbreviation {
    pub abbreviation: String,
    pub name: String,
    pub sql: String,
}

/// The ones that make sense for this connection.
pub fn abbreviations(connection: Option<Uuid>, cx: &App) -> Vec<Abbreviation> {
    let snippets = all(cx);
    let fitting = snippets
        .iter()
        .filter(|snippet| snippet.connection_id.is_none() || snippet.connection_id == connection);
    fitting
        .filter_map(|snippet| {
            Some(Abbreviation {
                abbreviation: snippet.abbreviation.clone()?,
                name: snippet.name.clone(),
                sql: snippet.sql.clone(),
            })
        })
        .collect()
}

fn new(sql: String) -> Snippet {
    Snippet {
        id: Uuid::new_v4(),
        name: String::new(),
        folder: String::new(),
        abbreviation: None,
        sql,
        connection_id: None,
    }
}

fn save(snippet: &Snippet, cx: &mut App) {
    let reply = State::global(cx).store.snippets().save(snippet);
    notices::report(reply, cx);
    reload(cx);
}

fn delete(id: Uuid, cx: &mut App) {
    let reply = State::global(cx).store.snippets().delete(id);
    notices::report(reply, cx);
    reload(cx);
}

/// Into the editor in front, or a new one.
fn insert(snippet: &Snippet, window: &mut Window, cx: &mut App) {
    match shell::active::<QueryEditor>(cx) {
        Some(editor) => editor.update(cx, |editor, cx| {
            editor.insert_snippet(&snippet.sql, window, cx);
        }),
        None => open(snippet, window, cx),
    }
}

/// As it is, so that running it asks for the placeholders.
fn open(snippet: &Snippet, window: &mut Window, cx: &mut App) {
    let connections = State::global(cx).connections.read(cx);
    let bound = snippet
        .connection_id
        .filter(|id| connections.profile(*id).is_some());
    let connection = bound.or_else(|| connections.active());
    let editor = query::open(&snippet.sql, connection, window, cx);
    editor.update(cx, |editor, cx| editor.set_name(snippet.name.clone(), cx));
}
