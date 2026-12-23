//! Saves how the window is arranged, and brings it back.

use std::collections::HashMap;

use gpui_kit::{
    App, Window,
    base::dock::{DockAreaState, DockPlacement, DockState, PanelState},
};
use otterbase_store::StoredDocument;
use serde_json::Value;
use uuid::Uuid;

use super::{document_tab, documents};
use crate::{
    registry::Registry,
    state::{State, notices},
};

/// The name of the main window's layout in the store.
pub const NAME: &str = "main";
/// Raise this if saved layouts can't be used any longer.
const VERSION: usize = 1;

/// Brings back the tabs and panels, or shows the default ones.
pub fn restore(
    layout: Option<Value>,
    stored: Vec<StoredDocument>,
    window: &mut Window,
    cx: &mut App,
) {
    let stored: HashMap<_, _> = stored.into_iter().map(|doc| (doc.id, doc)).collect();
    // A layout that makes no sense is not worth an error message.
    let layout = layout
        .and_then(|layout| serde_json::from_value::<DockAreaState>(layout).ok())
        .filter(|layout| layout.version == Some(VERSION))
        .map(|layout| only_known(layout, |id| stored.contains_key(&id)));
    super::documents(cx).update(cx, |documents, _| documents.stored = stored);
    let loaded = layout.is_some_and(|layout| {
        super::dock(cx).update(cx, |dock, cx| dock.load(layout, window, cx).is_ok())
    });
    super::dock(cx).update(cx, |dock, cx| {
        dock.set_version(Some(VERSION), cx);
        dock.set_center_emptiable(true, window, cx);
    });
    if !loaded {
        let tools = Registry::global(cx).tools.clone();
        for tool in tools.iter().filter(|tool| tool.open) {
            (tool.show)(window, cx);
        }
    }
    documents::ready(window, cx);
}

pub fn save(cx: &mut App) {
    let state = super::dock(cx).read(cx).dump(cx);
    if let Ok(state) = serde_json::to_value(state) {
        let layouts = State::global(cx).store.layouts();
        notices::report(layouts.set(NAME, state), cx);
    }
}

/// Leaves out tabs whose document isn't in the store.
fn only_known(mut layout: DockAreaState, known: impl Fn(Uuid) -> bool + Copy) -> DockAreaState {
    let docks = [
        &mut layout.left_dock,
        &mut layout.right_dock,
        &mut layout.bottom_dock,
    ];
    for dock in docks.into_iter().flatten() {
        let mut panel = dock.panel().clone();
        prune(&mut panel, known);
        *dock = DockState::new(panel, dock.placement(), dock.size(), dock.open());
    }
    prune(&mut layout.center, known);
    layout
}

fn prune(state: &mut PanelState, known: impl Fn(Uuid) -> bool + Copy) {
    state.children.retain(|child| {
        child.panel_name != document_tab::PANEL
            || document_tab::document_id(child).is_some_and(known)
    });
    for child in &mut state.children {
        prune(child, known);
    }
}

/// How much the side docks take away from the middle.
pub fn insets(cx: &App) -> [gpui_kit::Pixels; 3] {
    let dock = super::dock(cx).read(cx);
    [
        DockPlacement::Left,
        DockPlacement::Right,
        DockPlacement::Bottom,
    ]
    .map(|placement| {
        let size = dock.dock_size(placement);
        size.filter(|_| dock.is_dock_open(placement))
            .unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use gpui_kit::base::dock::{PanelInfo, PanelState};
    use serde_json::json;
    use uuid::Uuid;

    use super::{document_tab, prune};

    fn tab(info: serde_json::Value) -> PanelState {
        PanelState {
            info: PanelInfo::panel(info),
            ..PanelState::new(document_tab::PANEL)
        }
    }

    #[test]
    fn tabs_without_a_document_are_left_out() {
        let known = Uuid::new_v4();
        let mut group = PanelState::new("TabPanel");
        group.add_child(tab(json!({ "id": known })));
        group.add_child(tab(json!({ "id": Uuid::new_v4() })));
        group.add_child(tab(json!({ "id": 7 })));
        group.add_child(PanelState::new("object_tree"));
        let mut root = PanelState::new("StackPanel");
        root.add_child(group);
        prune(&mut root, |id| id == known);
        let left = &root.children[0].children;
        assert_eq!(left.len(), 2);
        assert_eq!(document_tab::document_id(&left[0]), Some(known));
        assert_eq!(left[1].panel_name, "object_tree");
    }
}
