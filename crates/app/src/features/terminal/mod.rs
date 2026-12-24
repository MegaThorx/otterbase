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

use gpui_kit::{App, Window};
use otterbase_core::{client::ClientProgram, driver};
use uuid::Uuid;

pub use panel::Terminals;

use crate::{
    registry::{Command, Menu, Place, Registry, Setting, SettingRow, TreeAction, TreeNode, text},
    shell,
    state::State,
};

/// Where the program of each driver is looked for. Empty for the usual places.
static PROGRAMS: Setting<String> = Setting::new("terminal.programs", String::new());
static SQLITE_PROGRAMS: Setting<String> = Setting::new("terminal.programs.sqlite", String::new());
static MYSQL_PROGRAMS: Setting<String> = Setting::new("terminal.programs.mysql", String::new());
const USUAL: &str = "Where this command line program is. Empty to look in the usual places.";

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
        .place(Place::new(
            "With a database that has a command line",
            |cx| active(cx).is_some_and(|id| client(id, cx).is_some()),
        )),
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
        registry.command(command.place(Place::new("In the terminal", |cx| {
            shell::tool::<Terminals>(cx).is_some()
        })));
    }
    registry.tree_action(
        TreeAction::new(
            "Command line",
            "6 terminal",
            |node, cx| matches!(node, TreeNode::Connection(id) if client(*id, cx).is_some()),
            |node, window, cx| open(Some(node.connection()), window, cx),
        )
        .rare(),
    );
    registry.setting(SettingRow::new("Terminal", |_| {
        text(&PROGRAMS, "Folder of psql", USUAL)
    }));
    registry.setting(SettingRow::new("Terminal", |_| {
        text(&MYSQL_PROGRAMS, "Folder of mysql or mariadb", USUAL)
    }));
    registry.setting(SettingRow::new("Terminal", |_| {
        text(&SQLITE_PROGRAMS, "Folder of sqlite3", USUAL)
    }));
}

fn active(cx: &App) -> Option<Uuid> {
    State::global(cx).connections.read(cx).active()
}

/// The program that belongs to the database of a connection, and its name.
fn client(connection: Uuid, cx: &App) -> Option<(&'static dyn ClientProgram, &'static str)> {
    let connections = State::global(cx).connections.read(cx);
    let driver = &connections.profile(connection)?.params.driver;
    let client = driver::by_id(driver)?.client()?;
    let name = match connections.connection(connection) {
        Some(open) => client.name_for(open.server()),
        None => client.name(),
    };
    Some((client, name))
}

fn programs(connection: Uuid, cx: &App) -> Option<PathBuf> {
    let connections = State::global(cx).connections.read(cx);
    let folder = match connections.profile(connection)?.params.driver.as_str() {
        "mysql" => MYSQL_PROGRAMS.get(cx),
        "sqlite" => SQLITE_PROGRAMS.get(cx),
        _ => PROGRAMS.get(cx),
    };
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
