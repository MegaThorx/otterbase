//! How the active connection is, in the waterline. Its name is in the title
//! bar.

use gpui_kit::{
    AnyElement, App, Window,
    assets::IconName,
    component::{Icon, Sizable as _, h_flex, tooltip::Tooltip},
    prelude::*,
    *,
};
use otterbase_core::{Connection, Identity};

use crate::{
    state::{State, connections::ConnectionState},
    ui::size,
};

/// Who can read along, in a sentence.
pub fn encryption_text(connection: &Connection) -> String {
    if connection.driver().is_file() {
        return String::new();
    }
    let through = match connection.profile().params.ssh {
        Some(_) => " It goes through an SSH tunnel.",
        None => "",
    };
    match &connection.server().encryption {
        Some(encryption) => {
            let identity = match encryption.identity {
                Identity::Unchecked => "but nobody checked who the server is",
                Identity::Authority => "and the server's certificate is trusted",
                Identity::Host => "and the server's certificate is right for this host",
            };
            format!(
                "Encrypted with {}, {identity}.{through}",
                encryption.version
            )
        }
        None if through.is_empty() && is_local(connection) => {
            "Not encrypted, but it never leaves this computer.".into()
        }
        None if through.is_empty() => "Not encrypted. Anyone on the way can read along.".into(),
        None => "Encrypted by SSH as far as the SSH server, and not beyond it.".into(),
    }
}

fn is_local(connection: &Connection) -> bool {
    let is_local = |host: &str| {
        host.starts_with(['/', '@'])
            || host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    };
    let params = &connection.profile().params;
    params.hosts().all(|(host, _)| is_local(host))
}

pub fn render(_: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let connections = State::global(cx).connections.read(cx);
    let Some(profile) = connections.active().and_then(|id| connections.profile(id)) else {
        return Some("Not connected".into_any_element());
    };
    let open = connections.connection(profile.id);
    let state = match connections.state(profile.id) {
        ConnectionState::Closed => "Not connected",
        ConnectionState::Connecting if connections.is_reconnecting(profile.id) => {
            "Lost, connecting again…"
        }
        ConnectionState::Connecting => "Connecting…",
        ConnectionState::Failed(_) => "Couldn't connect",
        ConnectionState::Open => open.map_or("", |open| open.server().version.as_str()),
    };
    // The version can go on with where it was built.
    let state = match open {
        Some(open) if connections.state(profile.id) == ConnectionState::Open => {
            let name = match state.contains("MariaDB") {
                true => "MariaDB",
                false => open.driver().name(),
            };
            let number = state.split([' ', '-']).next().unwrap_or_default();
            format!("{name} {number}")
        }
        _ => state.to_owned(),
    };
    let read_only = open.map_or(profile, Connection::profile).params.read_only;
    let row = h_flex()
        .gap(size(14.))
        .child(div().truncate().child(state))
        .when(read_only, |this| {
            this.child(div().flex_shrink_0().child("Read-only"))
        })
        .when_some(
            open.filter(|open| open.server().is_protected && !read_only),
            |this, _| {
                let text = "The file can't be written, so it was opened for reading only.";
                this.child(
                    div()
                        .id("protected")
                        .flex_shrink_0()
                        .child("Can't be written")
                        .tooltip(move |window, cx| Tooltip::new(text).build(window, cx)),
                )
            },
        )
        .children(open.filter(|open| !open.driver().is_file()).map(|open| {
            let encryption = &open.server().encryption;
            // Only what one might want to do something about gets an icon.
            let icon = match encryption {
                None if profile.params.ssh.is_none() && !is_local(open) => Some(IconName::LockOpen),
                _ => None,
            };
            let label = match (encryption, &open.profile().params.ssh) {
                (Some(_), Some(_)) => "SSH, encrypted",
                (Some(_), None) => "Encrypted",
                (None, Some(_)) => "SSH",
                (None, None) => "Not encrypted",
            };
            let text = SharedString::from(encryption_text(open));
            h_flex()
                .id("encryption")
                .flex_shrink_0()
                .gap_1()
                .children(icon.map(|icon| Icon::new(icon).xsmall()))
                .child(label)
                .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
        }));
    Some(row.into_any_element())
}
