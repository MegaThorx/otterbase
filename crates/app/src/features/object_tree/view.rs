//! Draws the tree and reacts to the keyboard and the mouse.

use gpui_kit::{
    assets::IconName,
    base::{
        TestSupportExt as _,
        actions::{SelectDown, SelectLeft, SelectRight, SelectUp},
    },
    component::{
        Icon, Sizable as _, h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu},
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};

use super::{
    ObjectTree, SYSTEM, drag,
    hint::{Drawn, Hint},
    rows::Row,
};
use crate::{
    registry::{Registry, TreeAction, TreeNode},
    state::State,
    ui::{
        self, ActiveLook as _, DragPreview, DraggedObject, Letters as _,
        menus::{self, Entry},
        size,
    },
};

/// Rows to move by with Page Up and Page Down.
const PAGE: usize = 20;

impl ObjectTree {
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return;
        };
        let ix = match self.selected_row() {
            Some((ix, _)) => ix.saturating_add_signed(by).min(last),
            None => 0,
        };
        self.select(ix, cx);
    }

    fn left(&mut self, cx: &mut Context<Self>) {
        let Some((ix, row)) = self.selected_row() else {
            return;
        };
        if row.expanded == Some(true) {
            self.toggle(ix, cx);
        } else if let Some(parent) = self.parent_of(ix) {
            self.select(parent, cx);
        }
    }

    fn right(&mut self, cx: &mut Context<Self>) {
        let Some((ix, row)) = self.selected_row() else {
            return;
        };
        match row.expanded {
            Some(false) => self.toggle(ix, cx),
            Some(true) => self.select(ix + 1, cx),
            None => {}
        }
    }

    /// Whether the menu of a row is there.
    pub(super) fn has_open_menu(&self, window: &Window, cx: &App) -> bool {
        let menu = self.menu.as_ref().and_then(WeakEntity::upgrade);
        menu.is_some_and(|menu| menu.focus_handle(cx).contains_focused(window, cx))
    }

    /// What Enter and a double click do: the first action for such a row, or
    /// showing what is in it.
    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else {
            return;
        };
        let node = row.node.clone();
        match node.filter(|node| default_action(node, cx).is_some()) {
            // The action may change the tree.
            Some(node) => window.defer(cx, move |window, cx| {
                activate(&node, window, cx);
            }),
            None => self.toggle(ix, cx),
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let selected = self.selected_row().map(|(ix, _)| ix);
        match (key.key.as_str(), selected) {
            ("enter", Some(ix)) => self.activate(ix, window, cx),
            ("space", Some(ix)) => self.toggle(ix, cx),
            ("home", _) => self.select(0, cx),
            ("end", _) => self.select(self.rows.len().saturating_sub(1), cx),
            ("pageup", _) => self.step(-(PAGE as isize), cx),
            ("pagedown", _) => self.step(PAGE as isize, cx),
            ("escape", _) if !self.filter.read(cx).value().is_empty() => {
                self.clear_filter(window, cx);
            }
            _ => {
                // Typing looks for a name.
                let Some(text) = key
                    .key_char
                    .clone()
                    .filter(|text| !text.trim().is_empty() && !text.chars().any(char::is_control))
                else {
                    return;
                };
                self.filter.update(cx, |filter, cx| {
                    filter.focus(window, cx);
                    filter.insert(text, window, cx);
                });
            }
        }
        cx.stop_propagation();
    }

    fn on_filter_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.clear_filter(window, cx),
            "down" => self.leave_filter(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[ix];
        let look = *cx.look();
        let is_selected = self.selected == Some(row.id);
        let muted = if is_selected { look.text } else { look.quiet };
        let is_group = row.icon.is_none() && row.expanded.is_some();
        let arrow = row.expanded.map(|expanded| {
            let icon = match expanded {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            };
            div()
                .id("arrow")
                .cursor_pointer()
                .child(Icon::new(icon).size(size(14.)).text_color(muted))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle(ix, cx);
                }))
        });
        let icon = match (row.busy, &row.icon) {
            (true, _) => Some(Spinner::new().xsmall().into_any_element()),
            (false, Some(icon)) => {
                let color = match row.muted {
                    true => muted.opacity(0.7),
                    false => ui::icon_color(icon, cx),
                };
                let icon = Icon::new(*icon).size(size(15.)).text_color(color);
                Some(icon.into_any_element())
            }
            _ => None,
        };
        let label = match &row.found {
            Some(range) => {
                let found = HighlightStyle {
                    background_color: Some(look.warning.opacity(0.35)),
                    ..HighlightStyle::default()
                };
                StyledText::new(row.label.clone())
                    .with_highlights([(range.clone(), found)])
                    .into_any_element()
            }
            None => row.label.clone().into_any_element(),
        };
        let drawn = Drawn::default();
        let mut detail = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(size(12.))
            .text_color(muted)
            .child(row.detail.clone());
        // Room is short for the detail before it is for the name.
        detail.style().flex_shrink = Some(1000.);
        let line = h_flex()
            .w_full()
            .h_full()
            .gap(size(7.))
            .pl(size(14. * row.depth as f32))
            .body()
            .child(div().w(size(14.)).flex_shrink_0().children(arrow))
            .children(icon.map(|icon| div().flex_shrink_0().child(icon)))
            .child(
                div()
                    .relative()
                    .min_w_0()
                    .truncate()
                    .when(row.muted || is_group, |this| this.text_color(muted))
                    .when((row.depth <= 1 && !is_group) || is_selected, |this| {
                        this.title_font()
                    })
                    .child(label)
                    .child(drawn.watch()),
            )
            .child(detail)
            .children(ui::environment_tag(row.environment, cx))
            .children(row.color.map(|color| ui::color_dot(color, cx)))
            .children(row.group.as_ref().and_then(|group| add_button(group, cx)));
        let id = row.id;
        let item = div()
            .id(ix)
            .test_support()
            .role(Role::TreeItem)
            .aria_label(row.label.clone())
            .aria_selected(is_selected)
            .h(size(28.))
            .px(size(8.))
            .rounded(size(10.))
            .map(|this| match is_selected {
                true => this.bg(look.chosen),
                false => this.hover(move |this| this.bg(look.chosen.opacity(0.35))),
            })
            .child(line)
            .on_mouse_down(MouseButton::Left, {
                let this = cx.weak_entity();
                move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.focus_handle.focus(window, cx);
                        this.select(ix, cx);
                    });
                }
            })
            .on_mouse_down(MouseButton::Right, {
                let this = cx.weak_entity();
                move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.focus_handle.focus(window, cx);
                        this.context = Some(id);
                        this.select(ix, cx);
                    });
                }
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // Groups have nothing else to do.
                if is_group || event.click_count() == 2 {
                    this.activate(ix, window, cx);
                }
            }));
        let hint = row.node.is_some();
        let hint = hint.then(|| Hint::new(row, drawn, cx.weak_entity()));
        let wrapper = div()
            .id(("row", id))
            .child(item)
            .when_some(hint, |this, hint| {
                this.tooltip(move |window, cx| hint.build(window, cx))
            });
        match dragged(row, cx) {
            Some(dragged) => drag::row(wrapper, row.node.as_ref(), row.label.clone(), cx)
                .on_drag(dragged, |dragged, _, _, cx| {
                    cx.new(|_| DragPreview(dragged.text.clone()))
                })
                .into_any_element(),
            None => drag::row(wrapper, row.node.as_ref(), row.label.clone(), cx).into_any_element(),
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        h_flex()
            .flex_shrink_0()
            .px(size(8.))
            .pb(size(6.))
            .gap(size(4.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(Self::on_filter_key))
                    .child(ui::search_field(&self.filter, cx)),
            )
            .child(
                ui::icon_button("tree-menu", IconName::Plus, "Add", cx).dropdown_menu(
                    move |menu, window, cx| {
                        let entries = tree_entries(&this, cx);
                        menus::fill(menu, entries, window, cx)
                    },
                ),
            )
    }
}

/// What can be done with the tree as a whole.
fn tree_entries(tree: &WeakEntity<ObjectTree>, cx: &App) -> Vec<Entry> {
    let (collapse, system) = (tree.clone(), SYSTEM.get(cx));
    let commands = [
        Entry::command("connection.add", "1 add", cx),
        Entry::command("connection.open_url", "1 add", cx),
        Entry::command("connection.open_file", "1 add", cx),
        Entry::command("catalog.refresh", "2 view", cx),
    ];
    let mut entries: Vec<_> = commands.into_iter().flatten().collect();
    entries.push(Entry::new("Collapse everything", "2 view", move |_, cx| {
        let _ = collapse.update(cx, ObjectTree::collapse_all);
    }));
    let show = Entry::new("Show system objects", "2 view", move |_, cx| {
        SYSTEM.set(!system, cx);
    });
    entries.push(show.checked(system));
    entries
}

fn default_action(node: &TreeNode, cx: &App) -> Option<TreeAction> {
    let registry = Registry::global(cx);
    let actions = registry.tree_actions.iter();
    let actions = actions.filter(|action| action.on_double_click);
    let mut actions = actions.chain(&registry.tree_defaults);
    actions.find(|action| (action.applies)(node, cx)).copied()
}

/// Does what a double click on this row does, if that is anything besides
/// showing what is in it.
pub fn activate(node: &TreeNode, window: &mut Window, cx: &mut App) -> bool {
    let action = default_action(node, cx);
    if let Some(action) = action {
        (action.run)(node, window, cx);
    }
    action.is_some()
}

fn dragged(row: &Row, cx: &App) -> Option<DraggedObject> {
    let Some(TreeNode::Object { connection, object }) = &row.node else {
        return None;
    };
    Some(DraggedObject {
        connection: *connection,
        text: ui::sql_name(object, ui::dialect(*connection, cx)?).into(),
        object: object.clone(),
    })
}

/// What the user can do with an object, wherever it is shown.
pub fn fill(node: &TreeNode, menu: PopupMenu, window: &mut Window, cx: &mut App) -> PopupMenu {
    menus::fill(menu, entries(node, cx), window, cx)
}

/// The list that a group of entries becomes if the menu gets too long. What
/// one opens, and what is needed often, is never in one.
fn list_of(group: &str) -> Option<&'static str> {
    Some(match group {
        MAKES => "New",
        "3 show" => "Show",
        "4 data" => "Data",
        "5 admin" => "Maintenance",
        "6 compare" => "Compare and back up",
        "7 change" => "Change",
        _ => return None,
    })
}

/// The group of the entries that make something.
const MAKES: &str = "2 new";

/// The same for a menu that has entries of its own.
pub fn entries(node: &TreeNode, cx: &App) -> Vec<Entry> {
    let actions = Registry::global(cx).tree_actions.iter();
    let mut actions: Vec<_> = actions
        .filter(|action| (action.applies)(node, cx))
        .collect();
    // What a double click does comes first.
    actions.sort_by_key(|action| (action.group, !action.on_double_click));
    let entries = actions.into_iter().map(|action| entry(action, node));
    entries.collect()
}

fn entry(action: &TreeAction, node: &TreeNode) -> Entry {
    let (run, node) = (action.run, node.clone());
    let mut entry = Entry::new(action.title, action.group, move |window, cx| {
        run(&node, window, cx)
    });
    entry.list = list_of(action.group);
    entry.danger = action.danger;
    entry
}

/// The “+” behind the name of a group, if something can be added to it. It
/// asks what, if there is a choice.
fn add_button(node: &TreeNode, cx: &App) -> Option<AnyElement> {
    let actions = Registry::global(cx).tree_actions.iter();
    let mut makes = actions.filter(|it| it.group == MAKES && (it.applies)(node, cx));
    let first = *makes.next()?;
    let button = |title: SharedString| {
        ui::icon_button("add-to-group", IconName::Plus, title, cx)
            .xsmall()
            .size(size(22.))
    };
    let button = match makes.next() {
        None => {
            let node = node.clone();
            button(first.title.into())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    (first.run)(&node, window, cx);
                })
                .into_any_element()
        }
        Some(_) => {
            let node = node.clone();
            button("New".into())
                .dropdown_menu(move |menu, window, cx| {
                    let mut entries = entries(&node, cx);
                    entries.retain(|entry| entry.group == MAKES);
                    menus::fill(menu, entries, window, cx)
                })
                .into_any_element()
        }
    };
    // Otherwise it would also open or close the group.
    let place = div()
        .id("add-place")
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation());
    Some(place.child(button).into_any_element())
}

/// Fills the place of the rows.
fn note(text: &'static str, cx: &App) -> impl IntoElement + use<> {
    h_flex()
        .size_full()
        .p(size(16.))
        .justify_center()
        .text_center()
        .body()
        .text_color(cx.look().quiet)
        .child(div().min_w_0().child(text))
}

impl Render for ObjectTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let connections = State::global(cx).connections.read(cx);
        if connections.profiles().next().is_none() && connections.folders().next().is_none() {
            return v_flex()
                .size_full()
                .pt(size(8.))
                .track_focus(&self.focus_handle)
                .child(self.header(cx))
                .child(note("Your connections and their tables appear here.", cx))
                .into_any_element();
        }
        let this = cx.weak_entity();
        let list = uniform_list(
            "rows",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                // The rows may have changed since the last frame.
                let range = range.start.min(this.rows.len())..range.end.min(this.rows.len());
                range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let is_empty = self.rows.is_empty();
        let nothing = is_empty.then(|| note("Nothing has this name.", cx));
        v_flex()
            .size_full()
            .child(self.header(cx))
            .child(
                drag::outside(div().id("tree"))
                    .key_context("Tree")
                    .track_focus(&self.focus_handle)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px(size(8.))
                    .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.step(-1, cx)))
                    .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.step(1, cx)))
                    .on_action(cx.listener(|this, _: &SelectLeft, _, cx| this.left(cx)))
                    .on_action(cx.listener(|this, _: &SelectRight, _, cx| this.right(cx)))
                    .on_key_down(cx.listener(Self::on_key))
                    .children(nothing)
                    .child(list)
                    .vertical_scrollbar(&self.scroll)
                    .context_menu(move |menu, window, cx| {
                        let own = cx.weak_entity();
                        let node = this.update(cx, |this, _| {
                            this.menu = Some(own);
                            let row = this.context.take().or(this.selected)?;
                            let row = &this.rows[this.index_of(row)?];
                            row.node.clone().or_else(|| row.group.clone())
                        });
                        match node.ok().flatten() {
                            Some(node) => fill(&node, menu, window, cx),
                            None => menu,
                        }
                    }),
            )
            .into_any_element()
    }
}
