//! The connections and what is in their databases, at the left.

mod actions;
mod contents;
mod memory;
mod rows;
#[cfg(test)]
mod tests;
mod view;

use std::time::Duration;

use gpui_kit::{
    base::dock::DockPlacement,
    component::input::{InputEvent, InputState},
    prelude::*,
    *,
};
use otterbase_core::catalog::{Catalog, ObjectKind, ObjectRef};
use uuid::Uuid;

use crate::{
    registry::{Registry, Setting, SettingRow, Tool, TreeNode, switch},
    shell,
    state::{
        State,
        catalogs::CatalogEvent,
        connections::{ConnectionState, ConnectionsEvent},
        settings::SettingValues,
    },
};
use memory::Memory;
use rows::{Built, Row, Source, View, Want};

pub use actions::selected;
pub use contents::icon_of;
pub use view::activate;

static SYSTEM: Setting<bool> = Setting::new("object_tree.system", false);

/// How long to wait before writing down what is expanded.
const SAVE_AFTER: Duration = Duration::from_millis(500);

pub fn register(registry: &mut Registry) {
    registry.tool::<ObjectTree>();
    actions::register(registry);
    registry.setting(SettingRow::new("General", |_| {
        switch(
            &SYSTEM,
            "Show system objects",
            "The database's own schemas, and what came with an extension.",
        )
    }));
    registry.on_start(|_, cx| memory::load(cx));
}

/// Builds a tree with this schema open, only to see how long it takes.
pub fn show_all(connection: Uuid, schema: &str, filter: &str, cx: &mut App) -> usize {
    let (path, row) = memory::path(connection, connection, &ObjectRef::schema(schema), None);
    let view = View {
        toggled: path.into_iter().map(|(id, _)| id).chain([row]).collect(),
        filter: filter.split_whitespace().map(str::to_owned).collect(),
        ..View::default()
    };
    rows::build(&sources(cx), &view).rows.len()
}

/// Shows an object in the tree, with everything around it expanded.
pub fn reveal(connection: Uuid, object: ObjectRef, window: &mut Window, cx: &mut App) {
    shell::show_tool::<ObjectTree>(window, cx);
    // A new panel is only there after this event.
    window.defer(cx, move |window, cx| {
        shell::focus_tool::<ObjectTree>(window, cx);
        if let Some(tree) = shell::tool::<ObjectTree>(cx) {
            tree.update(cx, |tree, cx| tree.reveal(connection, object, window, cx));
        }
    });
}

/// Whether the user is in the tree right now.
pub fn has_focus(window: &Window, cx: &App) -> bool {
    let tree = shell::tool::<ObjectTree>(cx);
    tree.is_some_and(|tree| tree.read(cx).focus_handle.is_focused(window))
}

pub struct ObjectTree {
    rows: Vec<Row>,
    /// The id of the selected row, which can be gone for a while.
    selected: Option<u64>,
    /// The row that was clicked with the right button.
    context: Option<u64>,
    filter: Entity<InputState>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    /// Several events often come at once, but one rebuild is enough.
    rebuilding: bool,
    /// An object to show as soon as its schema has been read.
    revealing: Option<(Uuid, ObjectRef)>,
    /// What was asked for already. If reading fails, it isn't tried again and
    /// again.
    asked: Vec<Want>,
    saving: Task<()>,
}

impl Tool for ObjectTree {
    const ID: &'static str = "object_tree";
    const TITLE: &'static str = "Connections";
    const PLACEMENT: DockPlacement = DockPlacement::Left;
    const SIZE: Pixels = px(280.);
    const OPEN: bool = true;
    const SHORTCUT: Option<&'static str> = Some("secondary-shift-e");

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = State::global(cx);
        let (connections, catalogs) = (state.connections.clone(), state.catalogs.clone());
        cx.subscribe(&connections, |this, _, event, cx| {
            if let ConnectionsEvent::Opened(id) = event {
                this.asked.retain(|want| want.connection() != *id);
                this.set_expanded(rows::connection_id(*id), false, true, cx);
            }
            this.rebuild_soon(cx);
        })
        .detach();
        cx.subscribe(&catalogs, |this, _, event, cx| match event {
            CatalogEvent::Changed(_) => this.rebuild_soon(cx),
        })
        .detach();
        cx.default_global::<Memory>();
        cx.observe_global::<Memory>(Self::rebuild_soon).detach();
        cx.observe_global::<SettingValues>(Self::rebuild_soon)
            .detach();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name"));
        cx.subscribe_in(&filter, window, |this, _, event, window, cx| match event {
            InputEvent::Change => this.filter_changed(cx),
            InputEvent::PressEnter { .. } => this.leave_filter(window, cx),
            _ => {}
        })
        .detach();
        let mut this = Self {
            rows: Vec::new(),
            selected: None,
            context: None,
            filter,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            rebuilding: false,
            revealing: None,
            asked: Vec::new(),
            saving: Task::ready(()),
        };
        this.rebuild_soon(cx);
        this
    }
}

impl Want {
    fn connection(&self) -> Uuid {
        match self {
            Self::Schema(connection, _) | Self::Server(connection) => *connection,
        }
    }
}

/// The connections as they are right now.
fn sources(cx: &App) -> Vec<Source> {
    let state = State::global(cx);
    let connections = state.connections.read(cx);
    let source = |id: Uuid| {
        let profile = connections.profile(id)?;
        let catalogs = state.catalogs.read(cx);
        let catalog = catalogs.catalog(id);
        let reading: Vec<String> =
            catalog
                .iter()
                .flat_map(|c| &c.schemas)
                .fold(Vec::new(), |mut reading, schema| {
                    if catalogs.is_reading_schema(id, &schema.name) {
                        reading.push(schema.name.clone());
                    }
                    reading
                });
        Some(Source {
            id,
            name: profile.name.clone().into(),
            color: profile.color,
            state: connections.state(id),
            is_reading_schema: Box::new(move |name| reading.iter().any(|other| other == name)),
            is_reading_server: catalogs.is_reading_server(id),
            catalog,
            databases: Vec::new(),
        })
    };
    let profiles = connections.profiles().map(|profile| profile.id);
    let profiles = profiles.filter(|id| connections.base(*id) == *id);
    let sources = profiles.filter_map(|id| {
        let databases = connections.databases(id);
        let databases = databases.filter_map(|(name, id)| Some((name.to_owned(), source(id)?)));
        Some(Source {
            databases: databases.collect(),
            ..source(id)?
        })
    });
    sources.collect()
}

impl ObjectTree {
    fn view(&self, cx: &App) -> View {
        let filter = self.filter.read(cx).value().to_lowercase();
        View {
            toggled: cx.global::<Memory>().toggled.clone(),
            system: SYSTEM.get(cx),
            filter: filter.split_whitespace().map(str::to_owned).collect(),
        }
    }

    fn rebuild_soon(&mut self, cx: &mut Context<Self>) {
        if !self.rebuilding {
            self.rebuilding = true;
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = this.update(cx, Self::rebuild);
            });
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.rebuilding = false;
        self.expand_revealed(cx);
        let Built { rows, mut wants } = rows::build(&sources(cx), &self.view(cx));
        self.rows = rows;
        wants.retain(|want| !self.asked.contains(want));
        self.asked.extend(wants.iter().cloned());
        if !wants.is_empty() {
            let catalogs = State::global(cx).catalogs.clone();
            catalogs.update(cx, |catalogs, cx| {
                for want in wants {
                    match want {
                        Want::Schema(connection, name) => {
                            catalogs.want_schema(connection, &name, cx);
                        }
                        Want::Server(connection) => catalogs.want_server(connection, cx),
                    }
                }
            });
        }
        cx.notify();
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.rows.iter().position(|row| row.id == id)
    }

    fn selected_row(&self) -> Option<(usize, &Row)> {
        let ix = self.index_of(self.selected?)?;
        Some((ix, &self.rows[ix]))
    }

    /// What the selected row stands for.
    pub fn selected_node(&self) -> Option<&TreeNode> {
        self.selected_row()?.1.node.as_ref()
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else {
            return;
        };
        self.selected = Some(row.id);
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        // The active connection follows the selection.
        if let Some(node) = &row.node {
            let id = node.connection();
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| connections.set_active(id, cx));
        }
        cx.notify();
    }

    /// The row this one is in.
    fn parent_of(&self, ix: usize) -> Option<usize> {
        let depth = self.rows.get(ix)?.depth;
        self.rows[..ix].iter().rposition(|row| row.depth < depth)
    }

    fn set_expanded(&mut self, id: u64, at_first: bool, expanded: bool, cx: &mut Context<Self>) {
        cx.default_global::<Memory>()
            .set_expanded(id, at_first, expanded);
        self.save_soon(cx);
        self.rebuild_soon(cx);
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else {
            return;
        };
        let (id, Some(expanded), node) = (row.id, row.expanded, row.node.clone()) else {
            return;
        };
        self.asked.clear();
        let connections = State::global(cx).connections.clone();
        match node {
            Some(TreeNode::Connection(connection)) => {
                let is_open = connections.read(cx).connection(connection).is_some();
                if !is_open {
                    // It is expanded once it is there.
                    connections
                        .update(cx, |connections, cx| drop(connections.open(connection, cx)));
                    return self.set_expanded(id, false, true, cx);
                }
            }
            Some(TreeNode::Object { connection, object })
                if object.kind == ObjectKind::Database =>
            {
                return self.toggle_database(connection, &object, !expanded, cx);
            }
            _ => {}
        }
        // Another flip away from how it was at first, or back to it.
        let memory = cx.default_global::<Memory>();
        if !memory.toggled.remove(&id) {
            memory.toggled.insert(id);
        }
        self.save_soon(cx);
        self.rebuild_soon(cx);
    }

    fn toggle_database(
        &mut self,
        connection: Uuid,
        object: &ObjectRef,
        expand: bool,
        cx: &mut Context<Self>,
    ) {
        let connections = State::global(cx).connections.clone();
        let id = connections.update(cx, |connections, cx| {
            let id = connections.add_database(connection, &object.name.name, cx)?;
            if expand {
                drop(connections.open(id, cx));
            }
            Some(id)
        });
        if let Some(id) = id {
            self.selected = Some(rows::connection_id(id));
            self.set_expanded(rows::connection_id(id), false, expand, cx);
        }
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        // The connections stay open; what is in them is closed.
        let connections: Vec<_> = self
            .rows
            .iter()
            .filter(|row| row.depth == 0 && row.expanded == Some(true))
            .map(|row| row.id)
            .collect();
        let memory = cx.default_global::<Memory>();
        memory.toggled.clear();
        memory.toggled.extend(connections);
        self.save_soon(cx);
        self.rebuild_soon(cx);
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.saving = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |_, cx| memory::save(cx));
        });
    }

    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        // To find something, everything has to be known.
        if !self.filter.read(cx).value().trim().is_empty() {
            let state = State::global(cx);
            let connections = state.connections.read(cx);
            let ids: Vec<_> = connections.profiles().map(|profile| profile.id).collect();
            let catalogs = state.catalogs.clone();
            catalogs.update(cx, |catalogs, cx| {
                ids.into_iter().for_each(|id| catalogs.want_all(id, cx));
            });
        }
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.rebuild_soon(cx);
    }

    /// Goes on with the keyboard at the first object found.
    fn leave_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        let first = self.rows.iter().position(|row| row.found.is_some());
        if let Some(ix) = first {
            self.select(ix, cx);
        }
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |filter, cx| {
            filter.set_value("", window, cx);
        });
        self.focus_handle.focus(window, cx);
        self.rebuild_soon(cx);
        self.scroll_to_selected(cx);
    }

    /// After the next rebuild.
    fn scroll_to_selected(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, cx| {
                if let Some((ix, _)) = this.selected_row() {
                    this.scroll.scroll_to_item(ix, ScrollStrategy::Center);
                    cx.notify();
                }
            });
        });
    }

    fn reveal(
        &mut self,
        connection: Uuid,
        object: ObjectRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.filter.read(cx).value().is_empty() {
            self.clear_filter(window, cx);
        }
        self.revealing = Some((connection, object));
        self.rebuild_soon(cx);
    }

    /// An object of the system only has a row if they all have.
    fn show_system_for(&self, connection: Uuid, object: &ObjectRef, cx: &mut Context<Self>) {
        let catalog = State::global(cx).catalogs.read(cx).catalog(connection);
        let is_system = catalog.is_some_and(|catalog| catalog.is_system(object));
        if is_system && !SYSTEM.get(cx) {
            SYSTEM.set(true, cx);
        }
    }

    /// Expands the way to the object that should be shown.
    fn expand_revealed(&mut self, cx: &mut Context<Self>) {
        let Some((connection, object)) = self.revealing.take() else {
            return;
        };
        self.show_system_for(connection, &object, cx);
        let state = State::global(cx);
        let base = state.connections.read(cx).base(connection);
        let is_open = state.connections.read(cx).state(connection) == ConnectionState::Open;
        let catalog = state.catalogs.read(cx).catalog(connection);
        let schema = catalog.as_deref().and_then(|catalog: &Catalog| {
            catalog
                .schema(&object.name.schema)
                .filter(|schema| schema.loaded)
        });
        let (path, row) = memory::path(base, connection, &object, schema.map(|schema| &**schema));
        // Touching the memory brings another rebuild, which must not go on
        // forever.
        let memory = cx.global::<Memory>();
        if path
            .iter()
            .any(|(id, at_first)| memory.toggled.contains(id) == *at_first)
        {
            let memory = cx.global_mut::<Memory>();
            for (id, at_first) in path {
                memory.set_expanded(id, at_first, true);
            }
            self.save_soon(cx);
        }
        self.selected = Some(row);
        self.scroll_to_selected(cx);
        // Where exactly it stands is only known once its schema has been read.
        if is_open && object.kind.is_in_schema() && schema.is_none() {
            self.revealing = Some((connection, object));
        }
    }
}

impl Focusable for ObjectTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
