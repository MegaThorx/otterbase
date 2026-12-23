//! The connections and what is in their databases, at the left.

mod drag;
mod rows;

use std::{collections::HashSet, rc::Rc};

use gpui_kit::{
    base::dock::DockPlacement,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        list::ListItem,
        menu::{PopupMenu, PopupMenuItem},
        spinner::Spinner,
        tree::{TreeEntry, TreeEvent, TreeState, tree},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::ObjectKind;
use uuid::Uuid;

use crate::{
    registry::{Registry, Tool, TreeNode, commands},
    state::{
        State,
        catalogs::CatalogEvent,
        connections::{ConnectionState, ConnectionsEvent},
    },
    ui,
};
use rows::{Row, Rows};

pub fn register(registry: &mut Registry) {
    registry.tool::<ObjectTree>();
}

/// Builds a tree with this schema open, only to see how long it takes.
pub fn show_all(connection: Uuid, schema: &str, cx: &mut App) {
    let connection = rows::connection_id(connection);
    let schema = rows::child_id(&connection, schema);
    let (items, _) = rows::build(&HashSet::from([connection, schema]), cx);
    cx.new(|cx| {
        let mut tree = TreeState::new(cx);
        tree.set_items(items, cx);
        tree
    });
}

struct ObjectTree {
    tree: Entity<TreeState>,
    /// What stands behind the items of `tree`, by their id.
    rows: Rc<Rows>,
    expanded: HashSet<SharedString>,
    /// Folders that were there before. New ones are shown open.
    seen: HashSet<Uuid>,
    /// Several events often come at once, but one rebuild is enough.
    rebuilding: bool,
    /// The row whose connection was made the active one last.
    selected: Option<SharedString>,
}

impl Tool for ObjectTree {
    const ID: &'static str = "object_tree";
    const TITLE: &'static str = "Connections";
    const PLACEMENT: DockPlacement = DockPlacement::Left;
    const OPEN: bool = true;
    const SHORTCUT: Option<&'static str> = Some("secondary-shift-e");

    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = State::global(cx);
        let (connections, catalogs) = (state.connections.clone(), state.catalogs.clone());
        cx.subscribe(&connections, |this, _, event, cx| {
            if let ConnectionsEvent::Opened(id) = event {
                this.expanded.insert(rows::connection_id(*id));
            }
            this.rebuild_soon(cx);
        })
        .detach();
        cx.subscribe(&catalogs, |this, _, event, cx| match event {
            CatalogEvent::Changed(id) => {
                if this.expanded.contains(&rows::connection_id(*id)) {
                    this.rebuild_soon(cx);
                }
            }
        })
        .detach();
        let tree = cx.new(|cx| TreeState::new(cx));
        cx.subscribe(&tree, Self::on_tree_event).detach();
        // The active connection follows the selection.
        cx.observe(&tree, |this, tree, cx| {
            let selected = tree.read(cx).selected_item().map(|item| item.id.clone());
            // Every rebuild comes here too, and must not take back what was
            // made active elsewhere.
            if selected == this.selected {
                return;
            }
            this.selected = selected;
            let node = this.selected.as_ref().and_then(|id| this.node(id));
            if let Some(id) = node.map(TreeNode::connection) {
                let connections = State::global(cx).connections.clone();
                connections.update(cx, |connections, cx| connections.set_active(id, cx));
            }
        })
        .detach();
        let mut this = Self {
            tree,
            rows: Rc::default(),
            expanded: HashSet::new(),
            seen: HashSet::new(),
            rebuilding: false,
            selected: None,
        };
        this.rebuild_soon(cx);
        this
    }
}

impl ObjectTree {
    fn node(&self, id: &SharedString) -> Option<&TreeNode> {
        self.rows.get(id)?.node.as_ref()
    }

    fn on_tree_event(&mut self, _: Entity<TreeState>, event: &TreeEvent, cx: &mut Context<Self>) {
        let id = match event {
            TreeEvent::Collapsed(id) => {
                self.expanded.remove(id);
                return;
            }
            TreeEvent::Expanded(id) => id.clone(),
        };
        let node = self.node(&id).cloned();
        self.expanded.insert(id);
        // What isn't known yet is read now.
        match node {
            Some(TreeNode::Connection(id)) => {
                let connections = State::global(cx).connections.clone();
                connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
            }
            Some(TreeNode::Object { connection, object }) if object.kind == ObjectKind::Schema => {
                let catalogs = State::global(cx).catalogs.clone();
                catalogs.update(cx, |catalogs, cx| {
                    catalogs.want_schema(connection, &object.name.schema, cx);
                });
            }
            _ => {}
        }
        self.rebuild_soon(cx);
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
        for folder in State::global(cx).connections.read(cx).folders() {
            if self.seen.insert(folder.id) {
                self.expanded.insert(rows::folder_id(folder.id));
            }
        }
        let (items, rows) = rows::build(&self.expanded, cx);
        self.rows = Rc::new(rows);
        // The selection follows the active connection, if that changed
        // elsewhere, such as by going to another tab.
        let active = State::global(cx).connections.read(cx).active();
        let selected = self.tree.read(cx).selected_item().map(|i| i.id.clone());
        let selected = selected.map(|id| match (self.node(&id), active) {
            (Some(TreeNode::Folder(_)), _) | (None, _) | (_, None) => id,
            (Some(node), Some(active)) if node.connection() == active => id,
            (_, Some(active)) => rows::connection_id(active),
        });
        self.selected = selected.clone();
        self.tree.update(cx, |tree, cx| {
            tree.set_items(items, cx);
            let selected = selected.and_then(|id| tree.index_of(&id));
            tree.set_selected_index(selected, cx);
        });
        cx.notify();
    }
}

impl Focusable for ObjectTree {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.tree.focus_handle(cx)
    }
}

impl Render for ObjectTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let add = |id: &'static str| {
            Button::new(id)
                .label("Add connection")
                .icon(assets::IconName::Plus)
                .small()
                .on_click(|_, window, cx| commands::run("connection.add", window, cx))
        };
        if self.rows.is_empty() {
            return v_flex()
                .size_full()
                .p_4()
                .gap_3()
                .items_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("No connections yet")
                .child(add("add-first").primary())
                .into_any_element();
        }
        let (rows, menu_rows) = (self.rows.clone(), self.rows.clone());
        v_flex()
            .size_full()
            .child(
                drag::outside(div().id("tree"))
                    .flex_1()
                    .min_h_0()
                    .p_1()
                    .child(
                        tree(&self.tree, move |ix, entry, _, _, cx| {
                            list_item(ix, entry, rows.get(&entry.item().id), cx)
                        })
                        .context_menu(move |_, entry, menu, _, cx| {
                            let row = menu_rows.get(&entry.item().id);
                            match row.and_then(|row| row.node.as_ref()) {
                                Some(node) => context_menu(node, menu, cx),
                                None => menu,
                            }
                        }),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .p_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(add("add-connection").ghost()),
            )
            .into_any_element()
    }
}

fn list_item(ix: usize, entry: &TreeEntry, row: Option<&Row>, cx: &App) -> ListItem {
    let muted = cx.theme().muted_foreground;
    let arrow = match entry.is_expanded() {
        true => assets::IconName::ChevronDown,
        false => assets::IconName::ChevronRight,
    };
    let label = entry.item().label.clone();
    let line = h_flex()
        .gap_1p5()
        .w_full()
        .pl(px(14. * entry.depth() as f32))
        .text_sm()
        .child(
            div()
                .w(px(14.))
                .flex_shrink_0()
                .when(entry.is_folder(), |this| {
                    this.child(Icon::new(arrow).xsmall().text_color(muted))
                }),
        );
    let Some(row) = row else {
        return ListItem::new(ix).child(line.child(label));
    };
    let icon = match row.busy {
        true => Spinner::new().xsmall().into_any_element(),
        false => Icon::new(row.icon)
            .xsmall()
            .text_color(muted)
            .into_any_element(),
    };
    let node = row.node.clone();
    let item = ListItem::new(ix)
        .px_1()
        .py_0p5()
        .accessibility_label(label.clone())
        .child(
            line.child(div().flex_shrink_0().child(icon))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(row.muted, |this| this.text_color(muted))
                        .child(label),
                )
                .children(row.environment.and_then(ui::environment_tag))
                .children(row.color.map(|color| ui::color_dot(color, cx))),
        )
        .on_click(move |event, window, cx| {
            if event.click_count() == 2
                && let Some(node) = &node
            {
                double_click(node, window, cx);
            }
        });
    drag::row(item, row.node.as_ref(), entry.item().label.clone(), cx)
}

fn double_click(node: &TreeNode, window: &mut Window, cx: &mut App) {
    let actions = &Registry::global(cx).tree_actions;
    let action = actions
        .iter()
        .find(|action| action.on_double_click && (action.applies)(node, cx));
    if let Some(action) = action.copied() {
        (action.run)(node, window, cx);
    }
}

fn context_menu(node: &TreeNode, mut menu: PopupMenu, cx: &App) -> PopupMenu {
    let actions = Registry::global(cx).tree_actions.iter();
    let mut actions: Vec<_> = actions
        .filter(|action| (action.applies)(node, cx))
        .collect();
    actions.sort_by_key(|action| action.group);
    let mut group = actions.first().map(|action| action.group);
    for action in actions {
        if group.replace(action.group) != Some(action.group) {
            menu = menu.separator();
        }
        let (run, node) = (action.run, node.clone());
        menu = menu.item(
            PopupMenuItem::new(action.title).on_click(move |_, window, cx| run(&node, window, cx)),
        );
    }
    menu
}

fn is_busy(state: &ConnectionState) -> bool {
    matches!(state, ConnectionState::Connecting)
}
