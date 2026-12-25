use std::{sync::Arc, time::Duration};

use gpui_kit::{
    assets::IconName,
    component::{ActiveTheme as _, Sizable as _, spinner::Spinner, v_flex},
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::{Catalog, Introspect, ObjectKind, ObjectName, Schemas, VirtualKey},
    diagram::{Contents, Graph, Link},
};
use otterbase_store::StoredDiagram;
use uuid::Uuid;

use super::{
    export::{self, Format},
    node_of, open, open_table, picker,
    saved::{self, Kept},
};
use crate::{
    features::{model, object_tree, virtual_keys},
    registry::{Document, DocumentEvent, Saved},
    state::{
        State,
        catalogs::CatalogEvent,
        connections::ConnectionsEvent,
        links::{self, LinksEvent},
        notices,
    },
    ui::{
        self, ActiveLook as _, DraggedObject, Letters as _, Scene,
        diagram::{DiagramEvent, DiagramView, TAB, Target},
        menus::{self, Entry},
    },
};

/// So long after the last change it is written to disk.
const PAUSE: Duration = Duration::from_millis(600);

pub struct DiagramDocument {
    pub id: Uuid,
    pub connection: Option<Uuid>,
    /// One that the user gave.
    name: Option<String>,
    pub contents: Contents,
    pub view: Entity<DiagramView>,
    /// What the diagram was made of.
    seen: Option<Source>,
    reading: Option<Task<()>>,
    saving: Option<Task<()>>,
    /// Written to the store at least once, or meant to be.
    is_dirty: bool,
    focus: FocusHandle,
    _changes: Vec<Subscription>,
}

struct Source {
    catalog: Arc<Catalog>,
    keys: Arc<Vec<VirtualKey>>,
    contents: Contents,
}

impl EventEmitter<DocumentEvent> for DiagramDocument {}

impl Document for DiagramDocument {
    const KIND: &'static str = "diagram";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kept = Kept::read(saved.state).unwrap_or_else(|| Kept::new(Contents::default()));
        let this = cx.weak_entity();
        let view = cx.new(|cx| {
            DiagramView::new(kept.look, window, cx)
                .menu(move |target, cx| target_entries(&this, target, cx))
                .drawable()
        });
        let state = State::global(cx);
        let (catalogs, connections, links) = (
            state.catalogs.clone(),
            state.connections.clone(),
            state.links.clone(),
        );
        let changes = vec![
            cx.subscribe_in(&view, window, Self::on_view),
            cx.subscribe(&catalogs, |this, _, event, cx| {
                let CatalogEvent::Changed(id) = event;
                if this.connection == Some(*id) {
                    this.follow(cx);
                }
            }),
            cx.subscribe(&connections, |this, _, event, cx| match event {
                ConnectionsEvent::Closed { id, .. } | ConnectionsEvent::Failed(id, _)
                    if this.connection == Some(*id) =>
                {
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe(&links, |this, _, event, cx| {
                let LinksEvent::Changed(place) = event;
                let own = this.connection.and_then(|id| links::place(id, cx));
                if own.as_ref() == Some(place) {
                    this.follow(cx);
                }
            }),
            cx.on_release(|this, cx| {
                if this.saving.take().is_some() {
                    this.write(cx);
                }
            }),
        ];
        let mut this = Self {
            id: kept.id,
            connection: saved.connection,
            name: kept.name,
            contents: kept.contents,
            view,
            seen: None,
            reading: None,
            saving: None,
            is_dirty: false,
            focus: cx.focus_handle(),
            _changes: changes,
        };
        this.follow(cx);
        this
    }

    fn save(&self, cx: &App) -> Saved {
        self.kept(cx).saved(self.connection)
    }

    /// Two that write to the same place would undo each other's changes.
    fn copy(&self, cx: &App) -> Saved {
        let kept = Kept {
            id: Uuid::new_v4(),
            name: Some(format!("{} (copy)", self.title(cx))),
            ..self.kept(cx)
        };
        kept.saved(self.connection)
    }

    fn title(&self, _: &App) -> SharedString {
        saved::title(self.name.as_deref(), &self.contents)
    }

    fn icon(&self) -> IconName {
        IconName::Workflow
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl DiagramDocument {
    pub fn kept(&self, cx: &App) -> Kept {
        Kept {
            id: self.id,
            name: self.name.clone(),
            contents: self.contents.clone(),
            look: self.view.read(cx).look().clone(),
        }
    }

    /// Whether everything that it shows is in its place.
    #[cfg(test)]
    pub fn is_ready(&self, cx: &App) -> bool {
        self.seen.is_some() && self.reading.is_none() && self.view.read(cx).is_ready()
    }

    fn catalog(&self, cx: &App) -> Option<Arc<Catalog>> {
        State::global(cx)
            .catalogs
            .read(cx)
            .catalog(self.connection?)
    }

    /// Takes over what is known about the database now, if that is something
    /// else than before.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let (Some(connection), Some(catalog)) = (self.connection, self.catalog(cx)) else {
            return cx.notify();
        };
        let catalogs = State::global(cx).catalogs.clone();
        let wanted: Vec<String> = self
            .contents
            .schemas()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let is_known = |name: &String| catalog.schema(name).is_none_or(|schema| schema.loaded);
        // The neighbors of a table can be anywhere.
        let needs_all = self.contents.around.is_some();
        let is_missing = match needs_all {
            true => catalog
                .schemas
                .iter()
                .any(|schema| !schema.system && !schema.loaded),
            false => !wanted.iter().all(is_known),
        };
        if catalog.schemas.is_empty() || is_missing {
            // This is called again once they are there. Asking twice does
            // nothing, but a failed attempt must not be repeated forever.
            if !catalogs.read(cx).is_reading(connection) && self.reading.is_none() {
                cx.defer(move |cx| {
                    catalogs.update(cx, |catalogs, cx| match needs_all {
                        true => catalogs.want_all(connection, cx),
                        false => {
                            for schema in &wanted {
                                catalogs.want_schema(connection, schema, cx);
                            }
                        }
                    });
                });
            }
            return cx.notify();
        }
        let keys = links::keys(connection, cx);
        let is_same = self.seen.as_ref().is_some_and(|seen| {
            Arc::ptr_eq(&seen.catalog, &catalog)
                && Arc::ptr_eq(&seen.keys, &keys)
                && seen.contents == self.contents
        });
        if is_same {
            return;
        }
        let old = self.view.read(cx).drawing().clone();
        let mut contents = self.contents.clone();
        let source = (catalog.clone(), keys.clone());
        let read = cx.background_spawn(async move {
            let (catalog, keys) = source;
            contents.carry_over(&old.graph, &catalog);
            let graph = match keys.is_empty() {
                true => Graph::read(&catalog, &contents),
                false => Graph::read(&catalog.with_virtual_keys(&keys), &contents),
            };
            let graph = (graph != old.graph).then_some(graph);
            (graph, contents)
        });
        let is_first = self.seen.is_none();
        self.reading = Some(cx.spawn(async move |this, cx| {
            let (graph, contents) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                if this.contents != contents {
                    this.contents = contents.clone();
                    this.changed(cx);
                }
                this.seen = Some(Source {
                    catalog,
                    keys,
                    contents,
                });
                match graph {
                    Some(graph) => this.view.update(cx, |view, cx| view.set_graph(graph, cx)),
                    None if is_first => {
                        let graph = this.view.read(cx).graph().clone();
                        this.view.update(cx, |view, cx| view.set_graph(graph, cx));
                    }
                    None => {}
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Reads the tables from the database again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(connection) = self.connection else {
            return;
        };
        if self.catalog(cx).is_none() {
            return self.connect(cx);
        }
        let graph = self.view.read(cx).graph();
        let shown = graph.tables.iter().map(|table| table.name.schema.clone());
        let named = self.contents.schemas().into_iter().map(str::to_owned);
        let mut schemas: Vec<String> = shown.chain(named).collect();
        schemas.sort();
        schemas.dedup();
        let what = Introspect {
            schemas: Schemas::Named(schemas),
            ..Introspect::default()
        };
        let catalogs = State::global(cx).catalogs.clone();
        catalogs.update(cx, |catalogs, cx| catalogs.read(connection, what, cx));
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(DocumentEvent::Changed);
        self.is_dirty = true;
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = this.update(cx, |this, cx| {
                this.saving = None;
                this.write(cx);
            });
        }));
    }

    /// The tab keeps it as well, but a closed one is gone.
    fn write(&self, cx: &App) {
        let place = self.connection.and_then(|id| links::place(id, cx));
        if let (Some(place), true) = (place, self.is_dirty) {
            let kept = self.kept(cx);
            let stored = StoredDiagram {
                id: self.id,
                place,
                name: kept.title().to_string(),
                state: kept.state(),
            };
            drop(State::global(cx).store.diagrams().save(&stored));
        }
    }

    pub fn rename(&mut self, name: String, cx: &mut Context<Self>) {
        self.name = Some(name);
        self.changed(cx);
        cx.notify();
    }

    /// Changes which tables are shown.
    pub fn change(&mut self, change: impl FnOnce(&mut Contents), cx: &mut Context<Self>) {
        change(&mut self.contents);
        self.changed(cx);
        self.follow(cx);
    }

    fn on_view(
        &mut self,
        _: &Entity<DiagramView>,
        event: &DiagramEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DiagramEvent::Changed => {
                self.changed(cx);
                cx.notify();
            }
            DiagramEvent::Open(table) => {
                if let Some(connection) = self.connection {
                    let table = table.clone();
                    window.defer(cx, move |window, cx| {
                        open_table(connection, table, window, cx)
                    });
                }
            }
            DiagramEvent::Draw { from, to } => {
                if let Some(connection) = self.connection {
                    let start = virtual_keys::Start {
                        table: from.0.clone(),
                        column: Some(from.1.clone()),
                        references: Some(to.0.clone()),
                        referenced_column: to.1.clone(),
                    };
                    window.defer(cx, move |window, cx| {
                        virtual_keys::ask(connection, start, window, cx);
                    });
                }
            }
            DiagramEvent::Remove(tables) => self.hide(tables.clone(), cx),
            DiagramEvent::RemoveLink(link) => self.remove_link(link, cx),
        }
    }

    fn hide(&mut self, tables: Vec<ObjectName>, cx: &mut Context<Self>) {
        self.change(
            |contents| {
                for table in tables {
                    contents.hide(table);
                }
            },
            cx,
        );
    }

    fn virtual_key(&self, link: &Link, cx: &App) -> VirtualKey {
        let tables = &self.view.read(cx).graph().tables;
        VirtualKey {
            table: tables[link.from].name.clone(),
            columns: link.columns.clone(),
            references: tables[link.to].name.clone(),
            referenced_columns: link.referenced_columns.clone(),
        }
    }

    fn remove_link(&mut self, link: &Link, cx: &mut Context<Self>) {
        if !link.is_virtual {
            let text = "Only virtual keys can be removed here. Open the designer of the table to \
                        drop a real one.";
            return notices::info("This foreign key is in the database", text, cx);
        }
        let key = self.virtual_key(link, cx);
        if let Some(connection) = self.connection {
            virtual_keys::remove(connection, &key, cx);
        }
    }

    /// Adds the tables that a table refers to, and those that refer to it.
    fn add_neighbors(&mut self, table: &ObjectName, cx: &mut Context<Self>) {
        let Some(connection) = self.connection else {
            return;
        };
        let Some(catalog) = links::linked(connection, cx) else {
            return;
        };
        let near = Graph::read(catalog.catalog(), &Contents::around(table.clone()));
        self.change(
            |contents| {
                near.tables
                    .into_iter()
                    .for_each(|table| contents.add(table.name))
            },
            cx,
        );
    }

    fn add_tables(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = self.connection else {
            return;
        };
        let this = cx.weak_entity();
        let graph = self.view.read(cx).graph().clone();
        let done =
            move |tables: std::collections::BTreeSet<ObjectName>, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    this.change(
                        |contents| tables.into_iter().for_each(|t| contents.add(t)),
                        cx,
                    );
                });
            };
        picker::choose(connection, &graph, done, window, cx);
    }

    /// Takes a table, or all of a schema, that was dragged out of the tree.
    fn take(&mut self, dragged: &DraggedObject, cx: &mut Context<Self>) {
        if Some(dragged.connection) != self.connection {
            let text = "A diagram shows tables of one connection only.";
            return notices::info("This is from another database", text, cx);
        }
        let object = dragged.object.clone();
        match object.kind {
            ObjectKind::Relation(_) | ObjectKind::Column => {
                self.change(|contents| contents.add(object.name.clone()), cx);
                self.view
                    .update(cx, |view, cx| view.reveal(&object.name, cx));
            }
            ObjectKind::Schema => {
                let schema = object.name.name;
                let catalog = self.catalog(cx);
                let Some(found) = catalog.as_ref().and_then(|c| c.schema(&schema)) else {
                    return;
                };
                if !found.loaded {
                    let text = "Open the schema in the tree first, so that its tables are known.";
                    return notices::info("The tables aren't known yet", text, cx);
                }
                let all = Graph::read(
                    catalog.as_deref().unwrap_or(&Catalog::default()),
                    &Contents::schema(&schema),
                );
                self.change(
                    |contents| {
                        let own = all.tables.into_iter().filter(|table| !table.is_outside);
                        own.for_each(|table| contents.add(table.name));
                    },
                    cx,
                );
            }
            _ => {}
        }
    }

    fn save_file(&mut self, format: Format, cx: &mut Context<Self>) {
        let view = self.view.read(cx);
        let (drawing, colors) = (view.drawing().clone(), view.file_colors(cx));
        export::save_file(drawing, self.title(cx), colors, format, cx);
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let [detail, search] = self.view.update(cx, |view, cx| view.controls(cx));
        let graph = self.view.read(cx).graph();
        let count = format!(
            "{}, {}",
            ui::count(graph.tables.len(), "table", "tables"),
            ui::count(graph.links.len(), "relation", "relations"),
        );
        let is_offline = self.catalog(cx).is_none();
        let is_reading = self.reading.is_some()
            || self
                .connection
                .is_some_and(|id| State::global(cx).catalogs.read(cx).is_reading(id));
        let this = cx.weak_entity();
        ui::bar()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .part_title()
                    .child(saved::heading(self.name.as_deref(), &self.contents)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .body()
                    .text_color(cx.look().quiet)
                    .child(count),
            )
            .when(is_reading, |bar| bar.child(Spinner::new().small()))
            .child(ui::gap())
            .when(is_offline, |bar| {
                bar.child(
                    ui::plain_button("connect", "Connect")
                        .tooltip("The diagram shows what the database was like before")
                        .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                )
            })
            .child(detail)
            .child(search)
            .child(menus::more_button(
                "more",
                move |_, cx| more_entries(&this, cx),
                cx,
            ))
    }
}

type Act = Box<dyn Fn(&mut DiagramDocument, &mut Window, &mut Context<DiagramDocument>)>;

fn entry(
    this: &WeakEntity<DiagramDocument>,
    title: &'static str,
    group: &'static str,
    act: Act,
) -> Entry {
    let this = this.clone();
    Entry::new(title, group, move |window, cx| {
        let _ = this.update(cx, |this, cx| act(this, window, cx));
    })
}

/// What the “…” of the bar has.
pub(super) fn more_entries(this: &WeakEntity<DiagramDocument>, cx: &App) -> Vec<Entry> {
    let entry = |title, group, act| entry(this, title, group, act);
    let mut entries = vec![entry(
        "Add tables…",
        "1 tables",
        Box::new(DiagramDocument::add_tables),
    )];
    entries.extend(Entry::command("diagram.refresh", "1 tables", cx));
    entries.extend([
        entry(
            "Arrange all tables again",
            "1 tables",
            Box::new(|this, window, cx| {
                this.view
                    .update(cx, |view, cx| view.ask_to_arrange(window, cx));
            }),
        ),
        entry(
            "Virtual keys…",
            "2 diagram",
            Box::new(|this, window, cx| {
                if let Some(id) = this.connection {
                    window.defer(cx, move |window, cx| virtual_keys::show(id, window, cx));
                }
            }),
        ),
        entry(
            "Rename…",
            "2 diagram",
            Box::new(|_, window, cx| {
                let this = cx.entity();
                window.defer(cx, move |window, cx| saved::rename(&this, window, cx));
            }),
        ),
        entry(
            "Save as SVG…",
            "3 file",
            Box::new(|this, _, cx| this.save_file(Format::Svg, cx)),
        ),
        entry(
            "Save as PNG…",
            "3 file",
            Box::new(|this, _, cx| this.save_file(Format::Png, cx)),
        ),
    ]);
    entries
}

/// What can be done with what is under the pointer.
pub(super) fn target_entries(
    this: &WeakEntity<DiagramDocument>,
    target: &Target,
    cx: &App,
) -> Vec<Entry> {
    let Some(document) = this.upgrade() else {
        return Vec::new();
    };
    let entry = |title, group, act| entry(this, title, group, act);
    let connection = document.read(cx).connection;
    match target {
        Target::Nothing => vec![entry(
            "Add tables…",
            "1 tables",
            Box::new(DiagramDocument::add_tables),
        )],
        Target::Link(link) => {
            let tables = &document.read(cx).view.read(cx).graph().tables;
            let ends = [link.from, link.to].map(|table| tables[table].name.clone());
            let ends = ends.into_iter().map(|table| {
                let this = this.clone();
                Entry::new(format!("Go to {}", table.name), "1 go", move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.view.update(cx, |view, cx| view.reveal(&table, cx));
                    });
                })
            });
            let mut entries: Vec<_> = ends.collect();
            if link.is_virtual {
                let link = link.clone();
                entries.push(entry(
                    "Remove this virtual key",
                    "2 remove",
                    Box::new(move |this, _, cx| this.remove_link(&link, cx)),
                ));
            }
            entries
        }
        Target::Tables(table, all) => {
            let mut entries = Vec::new();
            if let (Some(connection), [_]) = (connection, all.as_slice()) {
                let catalog = document.read(cx).catalog(cx);
                let node = node_of(connection, table, catalog.as_deref());
                // What opens it, and then the whole menu it has in the tree.
                let opens = object_tree::menu_entries(&node, cx).into_iter();
                entries.extend(opens.filter(|entry| entry.group == "1 open"));
                entries.push(Entry::list(
                    format!("The table “{}”", table.name),
                    "1 open",
                    move |menu, window, cx| object_tree::fill_menu(&node, menu, window, cx),
                ));
                let table = table.clone();
                entries.push(self::entry(
                    this,
                    "Add its neighbors",
                    "2 diagram",
                    Box::new(move |this, _, cx| this.add_neighbors(&table, cx)),
                ));
            }
            let (chosen, hidden) = (all.clone(), all.clone());
            entries.push(entry(
                "New diagram of the selection",
                "2 diagram",
                Box::new(move |this, window, cx| {
                    let contents = Contents::tables(chosen.iter().cloned());
                    if let Some(connection) = this.connection {
                        window.defer(cx, move |window, cx| open(connection, contents, window, cx));
                    }
                }),
            ));
            if let Some(connection) = connection.filter(|id| model::can_model(*id, cx)) {
                let what = model::What::Tables(all.iter().cloned().collect());
                entries.push(Entry::new(
                    "New model of the selection",
                    "2 diagram",
                    move |window, cx| {
                        model::of_database(connection, what.clone(), window, cx);
                    },
                ));
            }
            entries.push(entry(
                "Take out of the diagram",
                "3 out",
                Box::new(move |this, _, cx| this.hide(hidden.clone(), cx)),
            ));
            entries
        }
    }
}

impl Focusable for DiagramDocument {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.seen.is_some() {
            true => self.view.focus_handle(cx),
            false => self.focus.clone(),
        }
    }
}

impl Render for DiagramDocument {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = v_flex()
            .size_full()
            .key_context(TAB)
            .track_focus(&self.focus)
            .drag_over::<DraggedObject>(|this, _, _, cx| this.bg(cx.theme().drop_target))
            .on_drop(cx.listener(|this, dragged: &DraggedObject, _, cx| this.take(dragged, cx)));
        if !self.view.read(cx).is_drawn() {
            let connections = State::global(cx).connections.read(cx);
            let is_open = self
                .connection
                .is_some_and(|id| connections.connection(id).is_some());
            let is_connecting = self.connection.is_some_and(|id| {
                connections.state(id) == crate::state::connections::ConnectionState::Connecting
            });
            return view.child(match is_open || is_connecting {
                true => ui::empty(
                    Scene::Dive,
                    "Reading the tables…",
                    "The diagram appears as soon as they are known.",
                ),
                false => ui::empty(
                    Scene::Sleep,
                    "Not connected",
                    "Connect to the database to see the diagram.",
                )
                .child(
                    ui::primary_button("connect", "Connect")
                        .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                ),
            });
        }
        let is_empty = self.view.read(cx).graph().tables.is_empty();
        let view = view.child(self.toolbar(cx));
        if is_empty {
            let is_named = self.contents == Contents::default();
            let text = match is_named {
                true => "Drag tables from the tree into here, or add them from a list.",
                false => "Nothing is left to show. Add tables from a list.",
            };
            return view.child(
                ui::empty(Scene::Float, "There are no tables here", text).child(
                    ui::primary_button("add", "Add tables")
                        .on_click(cx.listener(|this, _, window, cx| this.add_tables(window, cx))),
                ),
            );
        }
        // The keys are for the tables as soon as they are there.
        if self.focus.is_focused(window) {
            let focus = self.view.focus_handle(cx);
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        view.child(div().flex_1().min_h_0().child(self.view.clone()))
    }
}
