//! Several groups of tabs next to each other, and moving things between them
//! without the mouse. Dragging tabs is what the dock does by itself.

use gpui_kit::{
    App, Entity, SharedString, Window,
    base::{
        Placement,
        dock::{DockArea, DockLayout, DockPlacement, InsertTarget, NodeId, PaneRef, PanelId},
    },
    component::menu::{PopupMenu, PopupMenuItem},
};

use super::{document_tab::DocumentTab, documents};
use crate::registry::{Command, Menu, Registry};

pub fn register(registry: &mut Registry) {
    let commands = [
        Command::new("tab.split_right", "Split right", |window, cx| {
            split_active(Placement::Right, window, cx);
        })
        .shortcut("secondary-\\")
        .enabled(documents::has_active),
        Command::new("tab.split_down", "Split down", |window, cx| {
            split_active(Placement::Bottom, window, cx);
        })
        .shortcut("secondary-shift-\\")
        .enabled(documents::has_active),
        Command::new("tab.join", "Put all tabs into one group", join).enabled(is_split),
        Command::new("tab.next", "Next tab", |window, cx| {
            step(true, window, cx);
        })
        .shortcut("ctrl-pagedown")
        .enabled(documents::has_active),
        Command::new("tab.previous", "Previous tab", |window, cx| {
            step(false, window, cx);
        })
        .shortcut("ctrl-pageup")
        .enabled(documents::has_active),
        Command::new("group.next", "Go to the next group of tabs", next_group)
            .shortcut("ctrl-alt-pagedown")
            .enabled(is_split),
    ];
    registry.command(
        Command::new(
            "tab.zoom",
            "Fill the window with the tabs, or go back",
            |window, cx| {
                if let Some(tab) = active(cx) {
                    zoom(tab.entity_id().into(), window, cx);
                }
            },
        )
        .menu(Menu::Window, "2 layout")
        .shortcut("shift-escape")
        .enabled(documents::has_active),
    );
    for command in commands {
        registry.command(command.menu(Menu::Window, "1 tabs"));
    }
    registry.command(
        Command::new("layout.reset", "Reset the layout", reset).menu(Menu::Window, "2 layout"),
    );
}

/// A group of tabs: its place in the dock, its tabs, and which one is shown.
type Group = (NodeId, Vec<PanelId>, usize);

/// The groups in the middle, in the order they are drawn.
fn groups(cx: &App) -> Vec<Group> {
    groups_of(super::dock(cx).read(cx))
}

fn groups_of(dock: &DockArea) -> Vec<Group> {
    let mut groups = Vec::new();
    if let Some(tree) = dock.layout(DockPlacement::Center) {
        tree.root().walk(&mut |node| {
            if let PaneRef::Tabs { panels, active_ix } = node.kind()
                && !panels.is_empty()
            {
                groups.push((node.id(), panels.to_vec(), active_ix));
            }
        });
    }
    groups
}

/// Whether several groups of tabs, and so several documents, are on show.
pub fn is_split(cx: &App) -> bool {
    groups(cx).len() > 1
}

fn active(cx: &App) -> Option<Entity<DocumentTab>> {
    super::documents(cx).read(cx).active_tab()
}

/// The group that the user works in.
pub(super) fn active_group(cx: &App) -> Option<NodeId> {
    let id = PanelId::from(active(cx)?.entity_id());
    let groups = groups(cx).into_iter();
    let mut groups = groups.filter(|(_, tabs, _)| tabs.contains(&id));
    groups.next().map(|(node, ..)| node)
}

/// Whether a tab is the one on show in its group.
pub(super) fn is_shown(tab: &Entity<DocumentTab>, cx: &App) -> bool {
    let id = PanelId::from(tab.entity_id());
    let mut groups = groups(cx).into_iter();
    groups.any(|(_, tabs, shown)| tabs.get(shown) == Some(&id))
}

/// What the user sees in the middle, one for each group.
#[cfg(test)]
pub fn shown_contents(cx: &App) -> Vec<super::Content> {
    let tabs = groups(cx).into_iter().map(|(_, tabs, shown)| tabs[shown]);
    let tabs = tabs.filter_map(|id| documents::by_panel(id, cx));
    tabs.filter_map(|tab| tab.read(cx).content().cloned())
        .collect()
}

fn split_active(side: Placement, window: &mut Window, cx: &mut App) {
    if let Some(tab) = active(cx) {
        split(&tab, side, window, cx);
    }
}

/// Puts a tab into a group of its own. If it is there already, a copy of it
/// goes into the new one.
pub(super) fn split(tab: &Entity<DocumentTab>, side: Placement, window: &mut Window, cx: &mut App) {
    let id = PanelId::from(tab.entity_id());
    let groups = groups(cx).into_iter();
    let mut groups = groups.filter(|(_, tabs, _)| tabs.contains(&id));
    let Some((node, tabs, _)) = groups.next() else {
        return;
    };
    let moved = match tabs.len() {
        1 => {
            let Some(copy) = documents::copy(tab, window, cx) else {
                return;
            };
            copy
        }
        _ => tab.clone(),
    };
    super::dock(cx).update(cx, |dock, cx| {
        dock.split_at(node, moved.entity_id().into(), side, window, cx);
    });
    documents::focus(&moved, window, cx);
}

/// Everything back into the group that the user works in.
fn join(window: &mut Window, cx: &mut App) {
    let Some(target) = active_group(cx) else {
        return;
    };
    let shown = active(cx);
    super::dock(cx).update(cx, |dock, cx| {
        for (node, tabs, _) in groups_of(dock) {
            for tab in tabs.into_iter().filter(|_| node != target) {
                let target = InsertTarget::Tabs {
                    node: target,
                    ix: None,
                    activate: false,
                };
                dock.move_panel(tab, target, window, cx);
            }
        }
    });
    if let Some(tab) = shown {
        documents::focus(&tab, window, cx);
    }
}

fn step(forward: bool, window: &mut Window, cx: &mut App) {
    let group = active_group(cx);
    let groups = groups(cx).into_iter();
    let mut groups = groups.filter(|(node, ..)| Some(*node) == group);
    if let Some((_, tabs, shown)) = groups.next() {
        let step = if forward { 1 } else { tabs.len() - 1 };
        show(tabs[(shown + step) % tabs.len()], window, cx);
    }
}

fn next_group(window: &mut Window, cx: &mut App) {
    let group = active_group(cx);
    let groups = groups(cx);
    let at = groups.iter().position(|(node, ..)| Some(*node) == group);
    let next = at.map_or(0, |at| (at + 1) % groups.len());
    if let Some((_, tabs, shown)) = groups.get(next) {
        show(tabs[*shown], window, cx);
    }
}

/// Brings a tab to the front and goes there.
pub(super) fn show(id: PanelId, window: &mut Window, cx: &mut App) {
    super::dock(cx).update(cx, |dock, cx| dock.select_panel(id, window, cx));
    if let Some(tab) = documents::by_panel(id, cx) {
        documents::focus(&tab, window, cx);
    }
}

/// One group of tabs, and the panels of the first start at their places.
fn reset(window: &mut Window, cx: &mut App) {
    let shown = active(cx);
    super::dock(cx).update(cx, |dock, cx| {
        let tabs = groups_of(dock).into_iter().flat_map(|(_, tabs, _)| tabs);
        let tabs: Vec<_> = tabs.filter_map(|id| dock.panel(id).cloned()).collect();
        let layout = tabs
            .into_iter()
            .fold(DockLayout::tabs(), |layout, tab| layout.panel_view(tab, cx));
        dock.set_center(layout, window, cx);
        for side in [
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
        ] {
            dock.remove_dock(side, window, cx);
        }
    });
    let tools = Registry::global(cx).tools.clone();
    for tool in tools.iter().filter(|tool| tool.open) {
        (tool.show)(window, cx);
    }
    if let Some(tab) = shown {
        show(tab.entity_id().into(), window, cx);
    }
}

/// Lets the group of a panel fill the window, or goes back.
pub(super) fn zoom(id: PanelId, window: &mut Window, cx: &mut App) {
    super::dock(cx).update(cx, |dock, cx| {
        if dock.is_zoomed() {
            return dock.set_zoomed_out(window, cx);
        }
        let sides = [
            DockPlacement::Center,
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
        ];
        let trees = sides.into_iter().filter_map(|side| dock.layout(side));
        let node = trees.filter_map(|tree| tree.find_panel_node(id)).next();
        if let Some(node) = node {
            dock.set_zoomed_in(node, window, cx);
        }
    });
}

pub(super) fn zoom_entry(id: PanelId, menu: PopupMenu, cx: &App) -> PopupMenu {
    let title = match super::dock(cx).read(cx).is_zoomed() {
        true => "Back to normal size",
        false => "Fill the window",
    };
    let item = PopupMenuItem::new(title).on_click(move |_, window, cx| zoom(id, window, cx));
    menu.separator().item(item)
}

/// Entries for the menu of a tab.
pub(super) fn tab_menu(tab: &Entity<DocumentTab>, menu: PopupMenu, cx: &App) -> PopupMenu {
    let entry = |title: &'static str, side| {
        let tab = tab.clone();
        PopupMenuItem::new(title).on_click(move |_, window, cx| split(&tab, side, window, cx))
    };
    let menu = menu
        .item(entry("Split right", Placement::Right))
        .item(entry("Split down", Placement::Bottom));
    zoom_entry(tab.entity_id().into(), menu, cx)
}

/// All tabs of a group by name, for when they don't fit next to each other.
/// The toolkit has a list too, but calls each of them “Unnamed”.
pub(super) fn list_tabs(
    of: PanelId,
    title: impl Fn(PanelId) -> Option<SharedString>,
    menu: PopupMenu,
    cx: &App,
) -> PopupMenu {
    let groups = groups(cx).into_iter();
    let mut groups = groups.filter(|(_, tabs, _)| tabs.contains(&of));
    let Some((_, tabs, _)) = groups.next().filter(|(_, tabs, _)| tabs.len() > 1) else {
        return menu;
    };
    tabs.into_iter().fold(menu.separator(), |menu, id| {
        let title = title(id).unwrap_or_else(|| "Unknown".into());
        let item = PopupMenuItem::new(title).checked(id == of);
        menu.item(item.on_click(move |_, window, cx| show(id, window, cx)))
    })
}
