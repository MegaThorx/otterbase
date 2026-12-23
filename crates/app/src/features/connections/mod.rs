//! Adding, opening, and closing connections.

mod add;
mod password;

use gpui_kit::{
    AnyElement, App, Window,
    component::{button::ButtonVariant, dialog::DialogButtonProps, h_flex},
    prelude::*,
    *,
};
use otterbase_core::{ConnectErrorKind, ConnectionProfile, parse_url};
use uuid::Uuid;

use crate::{
    features::query,
    registry::{Command, Menu, Registry, Side, StatusItem, TreeAction, TreeNode},
    shell,
    state::{
        State,
        connections::{ConnectionState, ConnectionsEvent},
        notices,
    },
    ui,
};

const SAMPLE: &str = "select * from information_schema.tables;\n";

pub fn register(registry: &mut Registry) {
    registry.command(
        Command::new("connection.add", "Add connection…", add::show)
            .menu(Menu::Connection, "1 list")
            .shortcut("secondary-shift-n"),
    );
    registry.command(
        Command::new("connection.open", "Connect", |_, cx| {
            with_active(cx, open);
        })
        .menu(Menu::Connection, "2 connection")
        .enabled(|cx| active_state(cx).is_some_and(can_open)),
    );
    registry.command(
        Command::new("connection.close", "Disconnect", |_, cx| {
            with_active(cx, close);
        })
        .menu(Menu::Connection, "2 connection")
        .enabled(|cx| active_state(cx).is_some_and(|state| !can_open(state))),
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
        "Remove…",
        "9 remove",
        |node, _| matches!(node, TreeNode::Connection(_)),
        |node, window, cx| confirm_remove(node.connection(), window, cx),
    ));
    registry.status(StatusItem {
        id: "connection",
        side: Side::Left,
        render: status,
    });
    registry.on_start(start);
}

fn can_open(state: ConnectionState) -> bool {
    matches!(state, ConnectionState::Closed | ConnectionState::Failed(_))
}

/// The state behind a connection's own row.
fn state(node: &TreeNode, cx: &App) -> Option<ConnectionState> {
    match node {
        TreeNode::Connection(id) => Some(State::global(cx).connections.read(cx).state(*id)),
        TreeNode::Object { .. } => None,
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
            .description("Otterbase forgets this connection. The database itself isn't changed.")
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
    let connections = State::global(cx).connections.clone();
    let handle = window.window_handle();
    cx.subscribe(&connections, move |_, event, cx| match event.clone() {
        ConnectionsEvent::Failed(id, error) if error.kind == ConnectErrorKind::Authentication => {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    password::ask(id, &error.message, window, cx);
                });
            });
        }
        ConnectionsEvent::Failed(id, error) => {
            let title = format!("Can't connect to {}", name(id, cx));
            notices::error(title, error.message, cx);
        }
        ConnectionsEvent::Closed { id, lost: true } => {
            let title = format!("The connection to {} was lost", name(id, cx));
            notices::error(
                title,
                "The server closed it. An open transaction is gone.",
                cx,
            );
        }
        _ => {}
    })
    .detach();
    open_from_environment(window, cx);
}

/// `OTTERBASE_URL` opens a connection at start, without saving it.
fn open_from_environment(window: &mut Window, cx: &mut App) {
    let url = std::env::var("OTTERBASE_URL").unwrap_or_default();
    if url.is_empty() {
        return;
    }
    let (params, credentials) = match parse_url(&url) {
        Ok(parsed) => parsed,
        Err(error) => return notices::error("OTTERBASE_URL can't be used", error.message, cx),
    };
    let profile = ConnectionProfile::new(params);
    let id = profile.id;
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| {
        connections.add_temporary(profile, cx);
        connections.set_active(id, cx);
        match credentials.password {
            Some(password) => connections.open_with_password(id, password, cx),
            None => drop(connections.open(id, cx)),
        }
    });
    if shell::documents(cx).read(cx).is_empty() {
        query::open(SAMPLE, Some(id), window, cx);
    }
}

/// The active connection and how it is doing.
fn status(_: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let connections = State::global(cx).connections.read(cx);
    let Some(profile) = connections.active().and_then(|id| connections.profile(id)) else {
        return Some("No connection".into_any_element());
    };
    let text = match connections.state(profile.id) {
        ConnectionState::Closed => format!("{} · not connected", profile.name),
        ConnectionState::Connecting => format!("{} · connecting…", profile.name),
        ConnectionState::Failed(_) => format!("{} · couldn't connect", profile.name),
        ConnectionState::Open => {
            let server = connections.connection(profile.id).map(|c| c.server());
            let version = server.map_or("", |server| server.version.as_str());
            format!("{} · {version}", profile.name)
        }
    };
    let row = h_flex()
        .gap_2()
        .children(profile.color.map(|color| ui::color_dot(color, cx)))
        .child(div().truncate().child(text));
    Some(row.into_any_element())
}
