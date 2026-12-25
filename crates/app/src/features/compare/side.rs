//! One of the two things that are compared: a connection with a schema, or a
//! file.

use std::path::{Path, PathBuf};

use gpui_kit::{
    assets::IconName,
    component::{button::Button, h_flex, menu::DropdownMenu as _, v_flex},
    prelude::*,
    *,
};
use otterbase_core::catalog::Catalog;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    features::transfer::parts::{PathEvent, PathField, Pick},
    state::State,
    ui::{self, ActiveLook as _, Choice, Letters as _, menus::Entry, size},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Connection,
    Snapshot,
    Script,
}

const KINDS: [(Kind, &str); 3] = [
    (Kind::Connection, "Connection"),
    (Kind::Snapshot, "Snapshot"),
    (Kind::Script, "SQL script"),
];

/// What is chosen, as it is saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chosen {
    pub kind: Kind,
    pub connection: Option<Uuid>,
    /// `None` for all of them.
    pub schema: Option<String>,
    pub file: Option<PathBuf>,
}

impl Chosen {
    pub fn on(connection: Uuid, schema: Option<String>) -> Self {
        Self {
            connection: Some(connection),
            schema,
            ..Self::default()
        }
    }
}

/// What a page takes for a side.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Takes {
    /// Also files, and all schemas at once.
    Definitions,
    /// One schema of a connection.
    Schema,
}

pub struct Side {
    label: &'static str,
    takes: Takes,
    kind: Choice<Kind>,
    connection: Choice<Option<Uuid>>,
    schema: Choice<Option<String>>,
    file: Entity<PathField>,
    /// Its label stands above it instead of in front.
    is_tall: bool,
    /// The schema that is meant once the server has said what it has.
    wish: Option<Option<String>>,
    /// For whose schemas the choice is.
    schemas_of: Option<Uuid>,
    /// The schemas that can be chosen.
    offered: Vec<String>,
    /// What everybody was told last.
    told: Chosen,
    _changes: Vec<Subscription>,
}

/// Something else is chosen now.
pub struct SideChanged;

impl EventEmitter<SideChanged> for Side {}

impl Side {
    pub fn new(
        label: &'static str,
        takes: Takes,
        chosen: Chosen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = Choice::new(KINDS.map(|(v, t)| (v, t.into())), window, cx);
        kind.select(chosen.kind, window, cx);
        let connection = Choice::new(connections(cx), window, cx);
        connection.select(chosen.connection, window, cx);
        let schema = Choice::new([(None, "".into())], window, cx);
        let file = cx.new(|cx| PathField::new("File", Pick::Open, "Path", window, cx));
        if let Some(path) = &chosen.file {
            file.update(cx, |file, cx| file.set_path(path, window, cx));
        }
        let state = State::global(cx);
        let (all, catalogs) = (state.connections.clone(), state.catalogs.clone());
        let changes = vec![
            cx.observe_in(kind.state(), window, |this, _, window, cx| {
                this.look(window, cx);
            }),
            cx.observe_in(connection.state(), window, |this, _, window, cx| {
                this.look(window, cx);
            }),
            cx.observe_in(schema.state(), window, |this, _, window, cx| {
                this.look(window, cx);
            }),
            cx.subscribe_in(&file, window, |this, _, event, window, cx| {
                if matches!(event, PathEvent::Settled) {
                    this.look(window, cx);
                }
            }),
            cx.observe_in(&all, window, |this, _, window, cx| {
                let options = connections(cx);
                this.connection.set_options(options, window, cx);
                this.look(window, cx);
            }),
            cx.subscribe_in(&catalogs, window, |this, _, _, window, cx| {
                this.look(window, cx);
            }),
        ];
        let mut this = Self {
            label,
            takes,
            kind,
            connection,
            schema,
            file,
            is_tall: false,
            wish: Some(chosen.schema.clone()),
            schemas_of: None,
            offered: Vec::new(),
            told: chosen,
            _changes: changes,
        };
        this.fill(window, cx);
        this
    }

    /// For a page where the sides stand next to a picture.
    pub fn tall(mut self) -> Self {
        self.is_tall = true;
        self
    }

    /// Chooses what this side is. Mostly it is a connection, so the choice is
    /// small.
    fn kind_button(&self, kind: Kind, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let icon = match kind {
            Kind::Connection => IconName::Database,
            Kind::Snapshot => IconName::Camera,
            Kind::Script => IconName::FileCode,
        };
        let name = KINDS.iter().find(|(known, _)| *known == kind);
        let name = name.map_or("", |(_, name)| name);
        let side = cx.entity();
        ui::icon_button("kind", icon, format!("What it is: {name}"), cx).dropdown_menu(
            move |menu, window, cx| {
                let entries = KINDS.map(|(other, name)| {
                    let side = side.clone();
                    let choose = move |window: &mut Window, cx: &mut App| {
                        let choice = side.read(cx).kind.state().clone();
                        choice.update(cx, |choice, cx| {
                            choice.set_selected_value(&other, window, cx);
                            cx.notify();
                        });
                    };
                    Entry::new(name, "kind", choose).checked(other == kind)
                });
                ui::menus::fill(menu, entries.into(), window, cx)
            },
        )
    }

    pub fn chosen(&self, cx: &App) -> Chosen {
        let kind = match self.takes {
            Takes::Definitions => self.kind.value(cx).unwrap_or_default(),
            Takes::Schema => Kind::Connection,
        };
        Chosen {
            kind,
            connection: self.connection.value(cx).flatten(),
            schema: match &self.wish {
                Some(wish) => wish.clone(),
                None => self.schema.value(cx).flatten(),
            },
            file: self.file.read(cx).path(cx),
        }
    }

    pub fn set(&mut self, chosen: Chosen, window: &mut Window, cx: &mut Context<Self>) {
        self.kind.select(chosen.kind, window, cx);
        self.connection.select(chosen.connection, window, cx);
        self.schemas_of = None;
        self.wish = Some(chosen.schema);
        if let Some(path) = &chosen.file {
            self.file
                .update(cx, |file, cx| file.set_path(path, window, cx));
        }
        self.look(window, cx);
    }

    /// The connection that is chosen, if this side is one.
    pub fn connection(&self, cx: &App) -> Option<Uuid> {
        let chosen = self.chosen(cx);
        chosen
            .connection
            .filter(|_| chosen.kind == Kind::Connection)
    }

    pub fn catalog(&self, cx: &App) -> Option<Arc<Catalog>> {
        let connection = self.connection(cx)?;
        State::global(cx).catalogs.read(cx).catalog(connection)
    }

    /// What it is called, in a few words.
    pub fn name(&self, cx: &App) -> String {
        let chosen = self.chosen(cx);
        match chosen.kind {
            Kind::Connection => {
                let name = chosen.connection.map(|id| connection_name(id, cx));
                let name = name.unwrap_or_default();
                match chosen.schema {
                    Some(schema) => format!("{schema} on {name}"),
                    None => name,
                }
            }
            _ => file_name(chosen.file.as_deref()),
        }
    }

    /// Goes to the server that is chosen, to learn what it has.
    pub fn connect(&self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection(cx) {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
        }
    }

    /// Follows what was chosen, and tells if it is something else.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connection = self.connection.value(cx).flatten();
        if connection != self.told.connection && connection != self.schemas_of {
            // The schemas of the one before mean nothing now.
            if self.schemas_of.is_some() {
                self.wish = Some(None);
            }
            self.schemas_of = None;
            self.connect(cx);
        }
        self.fill(window, cx);
        let chosen = self.chosen(cx);
        if chosen != self.told {
            self.told = chosen;
            cx.emit(SideChanged);
        }
        cx.notify();
    }

    /// Offers the schemas of the connection, once they are known.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let all = || (None, SharedString::from("All schemas"));
        let catalog = self.catalog(cx);
        let names: Vec<String> = catalog.iter().flat_map(|c| names(c)).collect();
        if names.is_empty() {
            // Nothing is known yet, but what was chosen before can be shown.
            let option = match &self.wish {
                Some(Some(name)) => (Some(name.clone()), name.clone().into()),
                _ if self.takes == Takes::Definitions => all(),
                _ => (None, "".into()),
            };
            self.offered.clear();
            if self.wish.is_some() && self.schema.value(cx) != Some(option.0.clone()) {
                self.schema.set_options([option], window, cx);
            }
            return;
        }
        let connection = self.connection(cx);
        let mut options: Vec<_> = names
            .iter()
            .map(|name| (Some(name.clone()), name.clone().into()))
            .collect();
        if self.takes == Takes::Definitions {
            options.insert(0, all());
        }
        if self.schemas_of != connection || self.wish.is_some() {
            self.schemas_of = connection;
            let wish = self.wish.take().flatten();
            let wish = wish.filter(|name| names.contains(name));
            let selected = wish.or_else(|| match self.takes {
                Takes::Definitions => self.own_database(cx),
                Takes::Schema => self.usual(cx).or_else(|| names.first().cloned()),
            });
            self.schema.set_options(options, window, cx);
            let selected = selected.filter(|name| names.contains(name));
            let first = match self.takes {
                Takes::Definitions => None,
                Takes::Schema => names.first().cloned(),
            };
            self.schema.select(selected.or(first), window, cx);
        } else if self.offered != names {
            self.schema.set_options(options, window, cx);
        }
        self.offered = names;
    }

    /// The schema that is meant when nobody names one.
    fn usual(&self, cx: &App) -> Option<String> {
        let connections = State::global(cx).connections.read(cx);
        let profile = connections.profile(self.connection(cx)?)?;
        let driver = otterbase_core::driver::by_id(&profile.params.driver)?;
        driver.default_schema(&profile.params)
    }

    /// Where a schema is a database, a connection is about one of them.
    fn own_database(&self, cx: &App) -> Option<String> {
        let connections = State::global(cx).connections.read(cx);
        let open = connections.connection(self.connection(cx)?)?;
        let is_one = open.capabilities().schemas_are_databases;
        is_one.then(|| self.usual(cx)).flatten()
    }
}

/// Names of two sides that are short enough for a tab: without the schemas if
/// the connections tell them apart.
pub fn short_names(sides: [&Entity<Side>; 2], cx: &App) -> Option<[String; 2]> {
    let names = sides.map(|side| side.read(cx).name(cx));
    if names.iter().any(String::is_empty) {
        return None;
    }
    let chosen = sides.map(|side| side.read(cx).chosen(cx));
    let [Some(a), Some(b)] = chosen.map(|side| side.connection) else {
        return Some(names);
    };
    Some(match a == b {
        true => names,
        false => [a, b].map(|id| connection_name(id, cx)),
    })
}

/// All schemas of the user's.
pub fn names(catalog: &Catalog) -> Vec<String> {
    let schemas = catalog.schemas.iter();
    let schemas = schemas.filter(|schema| !schema.system && schema.extension.is_none());
    schemas.map(|schema| schema.name.clone()).collect()
}

pub fn file_name(path: Option<&Path>) -> String {
    let name = path.and_then(Path::file_name);
    name.map_or(String::new(), |name| name.to_string_lossy().into_owned())
}

pub fn connection_name(id: Uuid, cx: &App) -> String {
    let connections = State::global(cx).connections.read(cx);
    let own = connections
        .profile(id)
        .map_or(String::new(), |profile| profile.name.clone());
    let base = connections.base(id);
    let mut databases = connections.databases(base);
    match databases.find(|(_, database)| *database == id) {
        Some((database, _)) if base != id => {
            let server = connections.profile(base).map(|profile| &*profile.name);
            format!("{database} on {}", server.unwrap_or_default())
        }
        _ => own,
    }
}

/// Every connection, and the other databases that are known of them.
pub fn connections(cx: &App) -> Vec<(Option<Uuid>, SharedString)> {
    let connections = State::global(cx).connections.read(cx);
    let mut found = vec![(None, SharedString::from("Choose a connection"))];
    for profile in connections.profiles() {
        if connections.base(profile.id) != profile.id {
            continue;
        }
        found.push((Some(profile.id), profile.name.clone().into()));
        for (_, id) in connections.databases(profile.id) {
            found.push((Some(id), connection_name(id, cx).into()));
        }
    }
    found
}

/// Both sides of a page, with what can be done with them. `below` belongs to
/// them, too.
pub fn sides_card(
    [now, wanted]: [&Entity<Side>; 2],
    swap: Button,
    action: Button,
    below: Option<Div>,
    cx: &App,
) -> Div {
    v_flex()
        .flex_shrink_0()
        .mt(size(10.))
        .mx(size(12.))
        .mb(size(8.))
        .px(size(14.))
        .py(size(10.))
        .gap(size(10.))
        .rounded(size(16.))
        .bg(cx.look().window)
        .child(
            h_flex()
                .gap(size(12.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .flex_wrap()
                        .gap_x(size(12.))
                        .gap_y(size(8.))
                        .child(div().flex_1().min_w(size(330.)).child(now.clone()))
                        .child(swap)
                        .child(div().flex_1().min_w(size(330.)).child(wanted.clone())),
                )
                .child(action),
        )
        .children(below)
}

/// The bar at the bottom of a page, with what can be done now.
pub fn bottom_bar(cx: &App) -> Div {
    h_flex()
        .flex_shrink_0()
        .w_full()
        .min_h(size(52.))
        .px(size(14.))
        .py(size(8.))
        .gap(size(10.))
        .body()
        .bg(cx.look().raised)
}

fn grow(mut part: Div, share: f32) -> Div {
    part.style().flex_grow = Some(share);
    part
}

impl Render for Side {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet = cx.look().quiet;
        let chosen = self.chosen(cx);
        let profile = chosen.connection.and_then(|id| {
            let connections = State::global(cx).connections.read(cx);
            connections.profile(id)
        });
        let is_connection = chosen.kind == Kind::Connection;
        let environment = profile
            .filter(|_| is_connection)
            .and_then(|profile| ui::environment_tag(profile.environment, cx));
        let label = div()
            .flex_shrink_0()
            .body()
            .text_color(quiet)
            .child(self.label);
        let kind = (self.takes == Takes::Definitions).then(|| self.kind_button(chosen.kind, cx));
        let fields = h_flex()
            .flex_1()
            .min_w_0()
            .gap(size(6.))
            .children(kind)
            .map(|row| match is_connection {
                true => row
                    .child(
                        div()
                            .map(|this| grow(this, 3.))
                            .flex_basis(px(0.))
                            .min_w_0()
                            .child(self.connection.field("Connection")),
                    )
                    .child(
                        div()
                            .map(|this| grow(this, 2.))
                            .flex_basis(px(0.))
                            // “All schemas” fits.
                            .min_w(size(122.))
                            .child(self.schema.field("Schema")),
                    ),
                false => row.child(div().flex_1().min_w_0().child(self.file.clone())),
            });
        match self.is_tall {
            true => v_flex()
                .w_full()
                .gap(size(6.))
                .child(
                    h_flex()
                        .min_h(size(22.))
                        .gap(size(8.))
                        .child(label)
                        .children(environment),
                )
                .child(h_flex().w_full().child(fields)),
            false => h_flex()
                .w_full()
                .gap(size(8.))
                .child(label)
                .children(environment)
                .child(fields),
        }
    }
}
