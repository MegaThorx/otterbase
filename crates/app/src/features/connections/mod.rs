//! The list of connections: adding, changing, opening, and closing them.

mod files;
mod folders;
mod form;
mod pill;
mod prompts;
mod quick;
mod status;

use gpui_kit::{
    App, Window,
    component::{button::ButtonVariant, dialog::DialogButtonProps},
};
use otterbase_core::{ConnectionParams, Remember};
use uuid::Uuid;

use crate::{
    features::query,
    registry::{Command, Menu, Place, Registry, Side, StatusItem, TreeAction, TreeNode},
    shell,
    state::{
        State,
        connections::{ConnectionState, ConnectionsEvent},
        notices,
    },
};

pub fn register(registry: &mut Registry) {
    registry.command(
        Command::new("connection.add", "Add connection…", form::add)
            .menu(Menu::Connection, "1 list")
            .shortcut("secondary-shift-n"),
    );
    registry.command(
        Command::new("connection.open_url", "Open a database URL…", quick::show)
            .menu(Menu::Connection, "1 list")
            .shortcut("secondary-shift-o"),
    );
    registry.command(
        Command::new(
            "connection.open_file",
            "Open a database file…",
            files::choose,
        )
        .menu(Menu::Connection, "1 list"),
    );
    registry.command(
        Command::new("connection.new_file", "New database file…", files::create)
            .menu(Menu::Connection, "1 list"),
    );
    registry.on_files(files::open);
    registry.command(
        Command::new("connection.add_folder", "New folder…", |window, cx| {
            folders::add(None, window, cx);
        })
        .menu(Menu::Connection, "1 list"),
    );
    registry.command(
        Command::new("connection.edit", "Edit connection…", |window, cx| {
            if let Some(id) = State::global(cx).connections.read(cx).active() {
                form::edit(id, window, cx);
            }
        })
        .menu(Menu::Connection, "2 connection")
        .place(Place::new("With a connection", |cx| {
            active_state(cx).is_some()
        })),
    );
    registry.command(
        Command::new("connection.open", "Connect", |_, cx| {
            with_active(cx, open);
        })
        .menu(Menu::Connection, "2 connection")
        .place(Place::new("With a closed connection", |cx| {
            active_state(cx).is_some_and(can_open)
        })),
    );
    registry.command(
        Command::new("connection.close", "Disconnect", |_, cx| {
            with_active(cx, close);
        })
        .menu(Menu::Connection, "2 connection")
        .place(Place::new("With an open connection", |cx| {
            active_state(cx).is_some_and(|state| !can_open(state))
        })),
    );
    registry.tree_action(TreeAction::new(
        "Connect",
        "1 connection",
        |node, cx| state(node, cx).is_some_and(can_open),
        |node, _, cx| open(node.connection(), cx),
    ));
    registry.tree_action(TreeAction::new(
        "Disconnect",
        "1 connection",
        |node, cx| state(node, cx).is_some_and(|state| !can_open(state)),
        |node, _, cx| close(node.connection(), cx),
    ));
    registry.tree_action(TreeAction::new(
        "Edit…",
        "8 edit",
        is_saved,
        |node, window, cx| form::edit(node.connection(), window, cx),
    ));
    registry.tree_action(
        TreeAction::new("Save…", "8 edit", is_temporary, |node, window, cx| {
            form::edit(node.connection(), window, cx)
        })
        .rare(),
    );
    registry.tree_action(
        TreeAction::new(
            "Duplicate…",
            "8 edit",
            |node, _| matches!(node, TreeNode::Connection(_)),
            |node, window, cx| form::duplicate(node.connection(), window, cx),
        )
        .rare(),
    );
    registry.tree_action(
        TreeAction::new(
            "Forget its passwords",
            "8 edit",
            |node, cx| {
                let connections = State::global(cx).connections.read(cx);
                let profile = connections.profile(node.connection());
                matches!(node, TreeNode::Connection(_))
                    && profile.is_some_and(|profile| profile.remember != Remember::Never)
            },
            |node, _, cx| {
                let connections = State::global(cx).connections.clone();
                connections.update(cx, |connections, cx| {
                    connections.forget_passwords(node.connection(), cx);
                });
            },
        )
        .rare(),
    );
    registry.tree_action(
        TreeAction::new(
            "Remove…",
            "9 remove",
            |node, _| matches!(node, TreeNode::Connection(_)),
            |node, window, cx| confirm_remove(node.connection(), window, cx),
        )
        .danger(),
    );
    let is_folder = |node: &TreeNode, _: &App| folder(node).is_some();
    registry.tree_action(TreeAction::new(
        "Add connection…",
        "1 add",
        is_folder,
        |node, window, cx| form::add_to(folder(node), window, cx),
    ));
    registry.tree_action(
        TreeAction::new("New folder…", "1 add", is_folder, |node, window, cx| {
            folders::add(folder(node), window, cx)
        })
        .rare(),
    );
    registry.tree_action(
        TreeAction::new("Rename…", "8 edit", is_folder, |node, window, cx| {
            if let Some(id) = folder(node) {
                folders::rename(id, window, cx);
            }
        })
        .rare(),
    );
    registry.tree_action(
        TreeAction::new(
            "Remove, and keep what is in it",
            "9 remove",
            is_folder,
            |node, _, cx| {
                if let Some(id) = folder(node) {
                    folders::remove(id, cx);
                }
            },
        )
        .danger(),
    );
    registry.title(pill::render);
    registry.status(StatusItem {
        id: "connection",
        side: Side::Left,
        render: status::render,
    });
    registry.on_start(start);
}

fn can_open(state: ConnectionState) -> bool {
    matches!(state, ConnectionState::Closed | ConnectionState::Failed(_))
}

fn folder(node: &TreeNode) -> Option<Uuid> {
    match node {
        TreeNode::Folder(id) => Some(*id),
        _ => None,
    }
}

fn is_temporary(node: &TreeNode, cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    matches!(node, TreeNode::Connection(id) if connections.is_temporary(*id))
}

fn is_saved(node: &TreeNode, cx: &App) -> bool {
    matches!(node, TreeNode::Connection(_)) && !is_temporary(node, cx)
}

/// The state behind a connection's own row.
fn state(node: &TreeNode, cx: &App) -> Option<ConnectionState> {
    match node {
        TreeNode::Connection(id) => Some(State::global(cx).connections.read(cx).state(*id)),
        TreeNode::Object { .. } | TreeNode::Folder(_) => None,
    }
}

fn active_state(cx: &App) -> Option<ConnectionState> {
    let connections = State::global(cx).connections.read(cx);
    Some(connections.state(connections.active()?))
}

fn with_active(cx: &mut App, act: fn(Uuid, &mut App)) {
    if let Some(id) = State::global(cx).connections.read(cx).active() {
        act(id, cx);
    }
}

fn open(id: Uuid, cx: &mut App) {
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| {
        connections.set_active(id, cx);
        drop(connections.open(id, cx));
    });
}

fn close(id: Uuid, cx: &mut App) {
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| connections.close(id, cx));
}

fn name(id: Uuid, cx: &App) -> String {
    let connections = State::global(cx).connections.read(cx);
    let profile = connections.profile(id);
    profile.map_or_else(String::new, |profile| profile.name.clone())
}

fn confirm_remove(id: Uuid, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    let title = format!("Remove “{}”?", name(id, cx));
    window.open_alert_dialog(cx, move |alert, _, _| {
        alert
            .title(title.clone())
            .description(
                "Otterbase forgets this connection and its passwords. The database itself \
                 isn't changed.",
            )
            .button_props(
                DialogButtonProps::default()
                    .ok_text("Remove")
                    .ok_variant(ButtonVariant::Danger)
                    .show_cancel(true),
            )
            .on_ok(move |_, _, cx| {
                let connections = State::global(cx).connections.clone();
                connections.update(cx, |connections, cx| connections.remove(id, cx));
                true
            })
    });
}

fn start(window: &mut Window, cx: &mut App) {
    prompts::listen(window, cx);
    let connections = State::global(cx).connections.clone();
    cx.subscribe(&connections, |_, event, cx| match event.clone() {
        ConnectionsEvent::Failed(id, error) => {
            let title = format!("Can't connect to {}", name(id, cx));
            notices::trouble(id, title, error.message, cx);
        }
        ConnectionsEvent::Closed { id, lost: true } => {
            let title = format!("The connection to {} was lost", name(id, cx));
            let message = "If a transaction was open, it is gone. Otterbase tries to connect \
                           again, but never repeats a statement.";
            notices::trouble(id, title, message, cx);
        }
        ConnectionsEvent::Opened(id) => {
            let connections = State::global(cx).connections.read(cx);
            let file = connections
                .profile(id)
                .map(|profile| profile.params.file.clone());
            let file = file.filter(|file| !file.is_empty() && file != ConnectionParams::IN_MEMORY);
            if let Some(file) = file {
                files::remember(&file, cx);
            }
        }
        _ => {}
    })
    .detach();
    open_from_environment(window, cx);
    for text in crate::cli::to_open() {
        files::open_text(&text, window, cx);
    }
}

/// `OTTERBASE_URL` opens a connection at start, without saving it.
fn open_from_environment(window: &mut Window, cx: &mut App) {
    let url = std::env::var("OTTERBASE_URL").unwrap_or_default();
    if url.is_empty() {
        return;
    }
    match quick::open(&url, cx) {
        Ok(id) if shell::documents(cx).read(cx).is_empty() => {
            query::open(files::sample(&url), Some(id), window, cx);
        }
        Ok(_) => {}
        Err(error) => notices::error("OTTERBASE_URL can't be used", error.message, cx),
    }
}
