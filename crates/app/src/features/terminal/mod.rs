//! A terminal, for the database's own command line program and for a shell.

mod colors;
mod keys;
mod links;
mod panel;
mod screen;
mod session;
#[cfg(test)]
mod tests;
mod view;

use std::path::PathBuf;

use gpui_kit::{
    App, Window,
    component::setting::{SettingField, SettingItem},
};
use uuid::Uuid;

pub use panel::Terminals;

use crate::{
    registry::{Command, Menu, Registry, Setting, SettingRow, TreeAction, TreeNode},
    shell,
    state::State,
};

/// Where `psql` and its kind are looked for. Empty for the usual places.
static PROGRAMS: Setting<String> = Setting::new("terminal.programs", String::new());

pub fn register(registry: &mut Registry) {
    registry.tool::<Terminals>();
    registry.command(
        Command::new(
            "terminal.client",
            "Command line of the database",
            |window, cx| {
                if let Some(id) = active(cx) {
                    open(Some(id), window, cx);
                }
            },
        )
        .menu(Menu::Connection, "6 terminal")
        .enabled(|cx| active(cx).is_some_and(|id| client(id, cx).is_some())),
    );
    registry.command(
        Command::new("terminal.shell", "New shell", |window, cx| {
            open(None, window, cx);
        })
        .menu(Menu::View, "1 tools"),
    );
    // Only these work while a program has the keyboard, see `keys`.
    for command in [
        Command::new("terminal.copy", "Copy from the terminal", |window, cx| {
            on_shown(window, cx, view::TerminalView::copy);
        })
        .shortcut("secondary-shift-c"),
        Command::new("terminal.paste", "Paste into the terminal", |window, cx| {
            on_shown(window, cx, view::TerminalView::paste);
        })
        .shortcut("secondary-shift-v"),
    ] {
        let command = command.context(view::CONTEXT);
        registry.command(command.enabled(|cx| shell::tool::<Terminals>(cx).is_some()));
    }
    registry.tree_action(TreeAction::new(
        "Command line",
        "6 terminal",
        |node, cx| matches!(node, TreeNode::Connection(id) if client(*id, cx).is_some()),
        |node, window, cx| open(Some(node.connection()), window, cx),
    ));
    registry.setting(SettingRow::new("Terminal", |_| {
        let field = SettingField::input(
            |cx| PROGRAMS.get(cx).into(),
            |value: gpui_kit::SharedString, cx| PROGRAMS.set(value.trim().to_owned(), cx),
        );
        SettingItem::new("Folder of psql", field.default_value("")).description(
            "Where the command line programs of the database are. Empty to look in the usual places.",
        )
    }));
}

fn active(cx: &App) -> Option<Uuid> {
    State::global(cx).connections.read(cx).active()
}

/// The name of the program that belongs to the database of a connection.
fn client(connection: Uuid, cx: &App) -> Option<&'static str> {
    let connections = State::global(cx).connections.read(cx);
    let driver = &connections.profile(connection)?.params.driver;
    let driver = otterbase_core::driver::by_id(driver)?;
    driver.client().map(|client| client.name())
}

fn programs(cx: &App) -> Option<PathBuf> {
    let folder = PROGRAMS.get(cx);
    (!folder.is_empty()).then(|| folder.into())
}

/// Opens a terminal with the program for a connection, or else a shell.
pub fn open(connection: Option<Uuid>, window: &mut Window, cx: &mut App) {
    shell::show_tool::<Terminals>(window, cx);
    // A new panel is only there after this event.
    window.defer(cx, move |window, cx| {
        if let Some(tool) = shell::tool::<Terminals>(cx) {
            tool.update(cx, |tool, cx| tool.open(connection, window, cx));
        }
    });
}

fn on_shown(
    _: &mut Window,
    cx: &mut App,
    act: fn(&mut view::TerminalView, &mut gpui_kit::Context<view::TerminalView>),
) {
    let shown = shell::tool::<Terminals>(cx).and_then(|tool| tool.read(cx).shown());
    if let Some(view) = shown {
        view.update(cx, act);
    }
}
