//! The active connection in the status bar.

use gpui_kit::{
    AnyElement, App, Window,
    assets::IconName,
    component::{ActiveTheme as _, Icon, Sizable as _, h_flex, tooltip::Tooltip},
    prelude::*,
    *,
};
use otterbase_core::{Connection, Identity};

use crate::{
    state::{State, connections::ConnectionState},
    ui,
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
        return Some("No connection".into_any_element());
    };
    let open = connections.connection(profile.id);
    let state = match connections.state(profile.id) {
        ConnectionState::Closed => "not connected",
        ConnectionState::Connecting if connections.is_reconnecting(profile.id) => {
            "lost, connecting again…"
        }
        ConnectionState::Connecting => "connecting…",
        ConnectionState::Failed(_) => "couldn't connect",
        ConnectionState::Open => open.map_or("", |open| open.server().version.as_str()),
    };
    let read_only = open.map_or(profile, Connection::profile).params.read_only;
    let theme = cx.theme();
    let row = h_flex()
        .gap_2()
        .children(profile.color.map(|color| ui::color_dot(color, cx)))
        .child(
            div()
                .truncate()
                .child(format!("{} · {state}", profile.name)),
        )
        .children(ui::environment_tag(profile.environment))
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
            let (icon, color) = match encryption {
                Some(encryption) if encryption.identity != Identity::Unchecked => {
                    (IconName::ShieldCheck, theme.success)
                }
                Some(_) => (IconName::Lock, theme.muted_foreground),
                None if profile.params.ssh.is_some() || is_local(open) => {
                    (IconName::LockOpen, theme.muted_foreground)
                }
                None => (IconName::LockOpen, theme.warning),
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
                .child(Icon::new(icon).xsmall().text_color(color))
                .child(label)
                .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
        }));
    Some(row.into_any_element())
}
