//! The shapes in the rows of a grid, on a map next to it.

mod document;
mod draw;
mod load;
#[cfg(test)]
mod tests;
mod tiles;

use gpui_kit::{App, Window};

use self::document::MapDocument;
use crate::{
    features::query::QueryEditor,
    registry::{Command, FixedKeys, Menu, Place, Registry, Saved},
    shell,
    ui::grid,
};

pub fn register(registry: &mut Registry) {
    registry.document::<MapDocument>();
    registry.command(
        Command::new("map.open", "Show on a map", open)
            .menu(Menu::Data, "4 chart")
            .place(Place::new("In rows with places", |cx| {
                let grid = grid::current(cx);
                grid.is_some_and(|grid| !load::columns(&grid.read(cx).snapshot(cx)).is_empty())
            })),
    );
    for (title, keys) in document::KEYS.iter().copied() {
        registry.fixed_keys(FixedKeys {
            title,
            keys,
            context: document::CONTEXT,
        });
    }
    tiles::register(registry);
}

fn open(window: &mut Window, cx: &mut App) {
    let Some(grid) = grid::current(cx) else {
        return;
    };
    // One map for each grid is enough.
    if let Some(map) = shell::find::<MapDocument>(cx, |map| map.is_of(&grid)) {
        return shell::show(&map, window, cx);
    }
    let connection = document::connection_of(&grid, cx);
    let saved = Saved {
        connection,
        ..Saved::default()
    };
    let editor = shell::active::<QueryEditor>(cx);
    let editor = editor.filter(|editor| editor.read(cx).results.read(cx).grid == grid);
    let map = shell::open_beside::<MapDocument>(saved, window, cx);
    map.update(cx, |map, cx| map.follow(grid, editor, cx));
}
