use std::time::Duration;

use gpui_kit::{
    assets::IconName,
    component::{
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{GrantObject, Grantee};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    INTERVALS, REFRESH, Section, activity::ActivityView, dashboard::Dashboard,
    maintenance::Maintenance, roles::RolesView, server::Server, settings::SettingsView,
    statements::StatementsView,
};
use crate::{
    registry::{Document, DocumentEvent, Saved},
    state::{
        State,
        connections::{ConnectionState, ConnectionsEvent},
    },
    ui::{self, Scene, menus::Entry},
};

/// The tab of a server.
pub struct Administration {
    connection: Option<Uuid>,
    pub(super) server: Entity<Server>,
    pub(super) section: Section,
    pub(super) dashboard: Entity<Dashboard>,
    pub(super) activity: Entity<ActivityView>,
    statements: Entity<StatementsView>,
    pub(super) maintenance: Entity<Maintenance>,
    pub(super) settings: Entity<SettingsView>,
    pub(super) roles: Entity<RolesView>,
    focus: FocusHandle,
}

pub(super) fn state(section: Section) -> Value {
    json!({ "section": section })
}

/// How often the live parts are read.
pub(super) fn interval(cx: &App) -> Option<Duration> {
    let seconds = REFRESH.get(cx);
    (seconds > 0).then(|| Duration::from_secs(seconds.into()))
}

impl EventEmitter<DocumentEvent> for Administration {}

impl Document for Administration {
    const KIND: &'static str = "admin";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let section = saved.state.get("section").cloned().unwrap_or_default();
        let section = serde_json::from_value(section).unwrap_or_default();
        let id = saved.connection.unwrap_or_default();
        let server = cx.new(|cx| Server::new(id, cx));
        cx.observe(&server, |_, _, cx| cx.notify()).detach();
        // The connection can also be opened from elsewhere.
        let connections = State::global(cx).connections.clone();
        cx.subscribe(&connections, |_, _, _: &ConnectionsEvent, cx| cx.notify())
            .detach();
        Self {
            connection: saved.connection,
            section,
            dashboard: cx.new(|_| Dashboard::new(server.clone())),
            activity: cx.new(|cx| ActivityView::new(server.clone(), window, cx)),
            statements: cx.new(|cx| StatementsView::new(server.clone(), window, cx)),
            maintenance: cx.new(|cx| Maintenance::new(server.clone(), window, cx)),
            settings: cx.new(|_| SettingsView::new(server.clone())),
            roles: cx.new(|cx| RolesView::new(server.clone(), window, cx)),
            server,
            focus: cx.focus_handle(),
        }
    }

    fn save(&self, cx: &App) -> Saved {
        Saved {
            connection: Some(self.connection_id(cx)),
            state: state(self.section),
            ..Saved::default()
        }
    }

    fn title(&self, _: &App) -> SharedString {
        self.section.title().into()
    }

    fn icon(&self) -> IconName {
        self.section.icon()
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }

    fn closing(&self, cx: &App) -> Option<SharedString> {
        self.roles.read(cx).unsaved()
    }

    fn is_kept(&self, cx: &App) -> bool {
        self.roles.read(cx).unsaved().is_none()
    }
}

impl Administration {
    pub fn connection_id(&self, cx: &App) -> Uuid {
        self.server.read(cx).id
    }

    pub fn show(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        cx.emit(DocumentEvent::Changed);
        cx.notify();
    }

    pub fn show_role(&mut self, role: Grantee, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Section::Roles, cx);
        self.roles
            .update(cx, |roles, cx| roles.select(role, window, cx));
    }

    pub fn new_role(&mut self, cx: &mut Context<Self>) {
        self.show(Section::Roles, cx);
        self.roles.update(cx, RolesView::ask_for_new);
    }

    /// Lets the user go through the roles and change what they may do with
    /// this object.
    pub fn show_object(
        &mut self,
        object: GrantObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show(Section::Roles, cx);
        self.roles
            .update(cx, |roles, cx| roles.show_object(object, window, cx));
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.server.update(cx, |server, cx| server.connect(cx));
    }

    /// Reads what is shown again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        match self.section {
            Section::Dashboard => self.dashboard.update(cx, Dashboard::refresh),
            Section::Sessions | Section::Locks => self.activity.update(cx, ActivityView::refresh),
            Section::Statements => self.statements.update(cx, StatementsView::refresh),
            Section::Maintenance => self.maintenance.update(cx, Maintenance::refresh),
            Section::Settings => self.settings.update(cx, SettingsView::refresh),
            Section::Roles => self.roles.update(cx, RolesView::refresh),
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let server = self.server.read(cx);
        let supported = |section: &Section| {
            let link = server.link();
            link.is_none_or(|link| section.is_supported(link.connection.capabilities()))
        };
        let tabs: Vec<_> = Section::TABS.into_iter().filter(supported).collect();
        let shown = self.section.tab();
        let chosen = tabs.iter().position(|section| *section == shown);
        let has_settings = supported(&Section::Settings);
        let is_live = self.section.is_live() && server.link().is_some();
        let this = cx.weak_entity();
        let titles: Vec<_> = tabs.iter().map(|section| section.title()).collect();
        ui::bar()
            .child(ui::segments("sections", titles, chosen, {
                let this = this.clone();
                move |ix, _, cx| {
                    let _ = this.update(cx, |this, cx| this.show(tabs[ix], cx));
                }
            }))
            .child(ui::gap())
            .children(
                (shown == Section::Dashboard && is_live)
                    .then(|| self.dashboard.read(cx).scope_button(&self.dashboard, cx))
                    .flatten(),
            )
            .when(is_live, |bar| bar.child(Self::interval_button(cx)))
            .child(ui::menus::more_button(
                "server-more",
                move |_, _| {
                    let entry = |title: &'static str, run: fn(&mut Self, &mut Context<Self>)| {
                        let this = this.clone();
                        Entry::new(title, "", move |_, cx| {
                            let _ = this.update(cx, run);
                        })
                    };
                    let mut entries =
                        vec![entry("Refresh", Self::refresh).keys_of("admin.refresh")];
                    if has_settings {
                        entries.push(entry("Database settings", |this, cx| {
                            this.show(Section::Settings, cx);
                        }));
                    }
                    entries
                },
                cx,
            ))
    }

    fn interval_button(cx: &App) -> impl IntoElement + use<> {
        let seconds = REFRESH.get(cx);
        let interval = INTERVALS.iter().find(|(value, _)| *value == seconds);
        let interval = interval.map_or("Custom", |(_, name)| *name);
        ui::select_button("interval", interval, cx)
            .tooltip("How often to read this. It stops while you look elsewhere.")
            .dropdown_menu(move |mut menu, _, _| {
                for (value, name) in INTERVALS {
                    menu = menu.item(
                        PopupMenuItem::new(name)
                            .checked(value == seconds)
                            .on_click(move |_, _, cx| REFRESH.set(value, cx)),
                    );
                }
                menu
            })
    }

    /// Shown while there is no session.
    fn placeholder(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let server = self.server.read(cx);
        let connections = State::global(cx).connections.read(cx);
        let name = connections.profile(server.id);
        let name = name.map_or_else(String::new, |profile| profile.name.clone());
        let is_connecting = connections.state(server.id) == ConnectionState::Connecting;
        if is_connecting || server.is_opening() {
            return ui::empty(Scene::Pair, format!("Connecting to {name}…"), "");
        }
        let problem = server.problem().unwrap_or_default();
        ui::empty(Scene::Float, "Not connected", problem).child(
            ui::primary_button("connect", format!("Connect to {name}"))
                .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
        )
    }
}

impl Focusable for Administration {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Administration {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_ready = self.server.read(cx).link().is_some();
        let locks = self.section == Section::Locks;
        self.activity
            .update(cx, |activity, _| activity.shows_locks = locks);
        let section: AnyElement = match self.section {
            _ if !is_ready => self.placeholder(cx).into_any_element(),
            Section::Dashboard => self.dashboard.clone().into_any_element(),
            Section::Sessions | Section::Locks => self.activity.clone().into_any_element(),
            Section::Statements => self.statements.clone().into_any_element(),
            Section::Maintenance => self.maintenance.clone().into_any_element(),
            Section::Settings => self.settings.clone().into_any_element(),
            Section::Roles => self.roles.clone().into_any_element(),
        };
        v_flex()
            .key_context("Administration")
            .size_full()
            .track_focus(&self.focus)
            .child(self.header(cx))
            .child(div().flex_1().min_h_0().child(section))
    }
}
