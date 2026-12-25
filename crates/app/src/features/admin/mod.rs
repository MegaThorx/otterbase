//! Looking after a server: a tab for each connection with its load, sessions,
//! locks, slowest statements, tables, and roles.

pub mod actions;
mod activity;
mod dashboard;
mod locks;
mod maintenance;
mod poll;
mod roles;
mod server;
mod settings;
mod statements;
#[cfg(test)]
mod tests;
mod tree;
mod view;

use gpui_kit::{App, Entity, Window, assets::IconName};
use otterbase_core::Capabilities;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use view::Administration;

use crate::{
    registry::{Command, Menu, Place, Registry, Saved, Setting, SettingRow, choice},
    shell,
    state::State,
};

/// Seconds between two looks at the server. 0 for only on request.
static REFRESH: Setting<u32> = Setting::new("admin.refresh", 2);

const INTERVALS: [(u32, &str); 7] = [
    (1, "Every second"),
    (2, "Every 2 seconds"),
    (5, "Every 5 seconds"),
    (10, "Every 10 seconds"),
    (30, "Every 30 seconds"),
    (60, "Every minute"),
    (0, "Only on request"),
];

/// The parts of the tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Section {
    #[default]
    Dashboard,
    Sessions,
    Locks,
    Statements,
    Maintenance,
    Settings,
    Roles,
}

impl Section {
    /// Those with a tab. The locks are a part of the sessions, and the
    /// settings are behind “…”.
    const TABS: [Self; 5] = [
        Self::Dashboard,
        Self::Sessions,
        Self::Statements,
        Self::Maintenance,
        Self::Roles,
    ];

    fn tab(self) -> Self {
        match self {
            Self::Locks => Self::Sessions,
            other => other,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Sessions | Self::Locks => "Sessions",
            Self::Statements => "Slowest queries",
            Self::Maintenance => "Maintenance",
            Self::Settings => "Database settings",
            Self::Roles => "Roles",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Dashboard => IconName::Activity,
            Self::Sessions | Self::Locks => IconName::Users,
            Self::Statements => IconName::Timer,
            Self::Maintenance => IconName::Wrench,
            Self::Settings => IconName::SlidersHorizontal,
            Self::Roles => IconName::UserCog,
        }
    }

    /// Whether it is read again and again.
    fn is_live(self) -> bool {
        matches!(self, Self::Dashboard | Self::Sessions | Self::Locks)
    }

    fn is_supported(self, can: &Capabilities) -> bool {
        match self {
            Self::Dashboard => can.monitoring,
            Self::Sessions | Self::Locks => can.sessions,
            Self::Statements => can.statement_statistics,
            Self::Maintenance => can.maintenance,
            Self::Settings => can.settings,
            Self::Roles => can.roles,
        }
    }
}

macro_rules! commands {
    ($registry:ident, $($id:literal, $title:literal, $section:ident;)*) => {
        $(
            $registry.command(
                Command::new($id, $title, |window, cx| {
                    show_active(Section::$section, window, cx);
                })
                .menu(Menu::Connection, "5 admin")
                .place(Place::new("With a server that shows it", |cx| can_show(active(cx), Section::$section, cx))),
            );
        )*
    };
}

pub fn register(registry: &mut Registry) {
    registry.document::<Administration>();
    commands! { registry,
        "admin.dashboard", "Dashboard", Dashboard;
        "admin.sessions", "Sessions", Sessions;
        "admin.locks", "Locks", Locks;
        "admin.statements", "Slowest queries", Statements;
        "admin.maintenance", "Maintenance", Maintenance;
        "admin.settings", "Database settings", Settings;
        "admin.roles", "Roles and privileges", Roles;
    }
    registry.command(
        Command::new("admin.refresh", "Read the server's state again", |_, cx| {
            if let Some(tab) = shell::active::<Administration>(cx) {
                tab.update(cx, |tab, cx| tab.refresh(cx));
            }
        })
        .shortcut("f5")
        .context("Administration")
        .place(Place::new("In the pages of the server", |cx| {
            shell::active::<Administration>(cx).is_some()
        })),
    );
    registry.setting(SettingRow::new("Administration", |_| {
        choice(
            &REFRESH,
            "Read the server's state",
            "For the dashboard, sessions, and locks. Nothing is read while they aren't visible.",
            &INTERVALS,
        )
    }));
    tree::register(registry);
}

fn active(cx: &App) -> Option<Uuid> {
    State::global(cx).connections.read(cx).active()
}

/// Whether the server supports it. Before we are connected, nobody knows.
fn can_show(connection: Option<Uuid>, section: Section, cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    connection.is_some_and(|id| connections.can_administrate(id, |can| section.is_supported(can)))
}

fn show_active(section: Section, window: &mut Window, cx: &mut App) {
    if let Some(id) = active(cx) {
        open(id, section, window, cx);
    }
}

/// Shows a part of a server's tab. If the one in front belongs to this server,
/// it is used.
pub fn open(
    connection: Uuid,
    section: Section,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Administration> {
    if let Some(tab) = shell::active::<Administration>(cx)
        && tab.read(cx).connection_id(cx) == connection
    {
        tab.update(cx, |tab, cx| tab.show(section, cx));
        return tab;
    }
    let saved = Saved {
        connection: Some(connection),
        state: view::state(section),
        ..Saved::default()
    };
    let tab = shell::open::<Administration>(saved, window, cx);
    tab.update(cx, |tab, cx| tab.connect(cx));
    tab
}
