use std::sync::Arc;

use gpui_kit::{
    base::dock::{
        DockArea, DockPlacement, Panel as BasePanel, PanelEvent, PanelId, PanelView, register_panel,
    },
    component::{
        dock::{Panel, PanelControl, panel_handle},
        menu::{PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};

use super::{document_tab, documents, groups};
use crate::registry::{Registry, Tool};

/// The frame around a [`Tool`]. It is what the dock sees.
struct ToolPanel<T: Tool> {
    tool: Entity<T>,
}

/// The one panel of each type, while it is in the dock.
struct Shown<T: Tool>(WeakEntity<ToolPanel<T>>);

impl<T: Tool> Global for Shown<T> {}

fn build<T: Tool>(window: &mut Window, cx: &mut App) -> Arc<dyn PanelView> {
    let tool = cx.new(|cx| T::new(window, cx));
    let panel = cx.new(|_| ToolPanel { tool });
    cx.set_global(Shown(panel.downgrade()));
    panel_handle(panel)
}

fn shown<T: Tool>(cx: &App) -> Option<Entity<ToolPanel<T>>> {
    cx.try_global::<Shown<T>>()?.0.upgrade()
}

/// The tool, if it is in the dock.
pub fn tool<T: Tool>(cx: &App) -> Option<Entity<T>> {
    Some(shown::<T>(cx)?.read(cx).tool.clone())
}

/// Lets saved layouts bring the tool back.
pub fn register_tool<T: Tool>(cx: &mut App) {
    register_panel(cx, T::ID, |_, window, cx| build::<T>(window, cx));
}

/// Shows a tool where the user left it, or at its usual place.
pub fn show_tool<T: Tool>(window: &mut Window, cx: &mut App) {
    let dock = super::dock(cx);
    match shown::<T>(cx) {
        Some(panel) => dock.update(cx, |dock, cx| {
            let id = panel.entity_id().into();
            dock.select_panel(id, window, cx);
        }),
        None => {
            let panel = build::<T>(window, cx);
            dock.update(cx, |dock, cx| {
                dock.add_panel_view(panel, T::PLACEMENT, Some(T::SIZE), window, cx);
            });
        }
    }
    let Some(id) = shown::<T>(cx).map(|panel| PanelId::from(panel.entity_id())) else {
        return;
    };
    dock.update(cx, |dock, cx| open_dock_of(dock, id, window, cx));
}

/// The panels of a first start, each at its usual place. The first one of a
/// side is on show.
pub(super) fn show_usual(window: &mut Window, cx: &mut App) {
    let tools = Registry::global(cx).tools.clone();
    for tool in tools.iter().filter(|tool| tool.open) {
        (tool.show)(window, cx);
    }
    for side in SIDES {
        let mut tools = tools.iter().filter(|tool| tool.open);
        if let Some(tool) = tools.find(|tool| tool.placement == side) {
            (tool.show)(window, cx);
        }
    }
}

/// The user may have moved it to any side, and closed that.
fn open_dock_of(dock: &mut DockArea, id: PanelId, window: &mut Window, cx: &mut Context<DockArea>) {
    let side = SIDES.into_iter().find(|side| {
        let tree = dock.layout(*side);
        tree.is_some_and(|tree| tree.find_panel_node(id).is_some())
    });
    if let Some(side) = side
        && !dock.is_dock_open(side)
    {
        dock.toggle_dock(side, window, cx);
    }
}

fn hide_dock_of(dock: &mut DockArea, id: PanelId, window: &mut Window, cx: &mut Context<DockArea>) {
    let side = SIDES.into_iter().find(|side| {
        let tree = dock.layout(*side);
        tree.is_some_and(|tree| tree.find_panel_node(id).is_some())
    });
    if let Some(side) = side.filter(|side| dock.is_dock_open(*side)) {
        dock.toggle_dock(side, window, cx);
    }
}

/// Moves a tool to a side of the window, which opens for it.
pub(super) fn move_to(
    id: PanelId,
    side: DockPlacement,
    size: Option<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    super::dock(cx).update(cx, |dock, cx| {
        if let Some(panel) = dock.panel(id).cloned() {
            let old = SIDES.into_iter().find(|side| {
                let tree = dock.layout(*side);
                tree.is_some_and(|tree| tree.find_panel_node(id).is_some())
            });
            let size = size.or_else(|| dock.dock_size(old?));
            dock.add_panel_view(panel, side, size, window, cx);
            open_dock_of(dock, id, window, cx);
        }
    });
}

/// Documents live in the middle and tools at the sides, but the dock lets
/// anything be dropped anywhere. Also takes away sides that were left empty,
/// so that there is no hole.
pub(super) fn tidy(window: &mut Window, cx: &mut App) {
    let is_document = |dock: &DockArea, id: PanelId, cx: &App| {
        let panel = dock.panel(id);
        panel.is_some_and(|panel| panel.panel_name(cx) == document_tab::PANEL)
    };
    let dock = super::dock(cx);
    let strays: Vec<_> = {
        let dock = dock.read(cx);
        let sides = SIDES.into_iter().filter_map(|side| dock.layout(side));
        sides
            .flat_map(|tree| tree.panels())
            .filter(|id| is_document(dock, *id, cx))
            .collect()
    };
    for id in strays {
        documents::bring_back(id, window, cx);
    }
    let strays: Vec<_> = {
        let dock = dock.read(cx);
        let panels = dock.layout(DockPlacement::Center).into_iter();
        let panels = panels.flat_map(|tree| tree.panels());
        let tools = &Registry::global(cx).tools;
        let homes = panels.filter_map(|id| {
            let name = dock.panel(id)?.panel_name(cx);
            let tool = tools.iter().find(|tool| tool.id == name)?;
            Some((id, tool.placement, tool.size))
        });
        homes.collect()
    };
    for (id, side, size) in strays {
        move_to(id, side, Some(size), window, cx);
    }
    dock.update(cx, |dock, cx| {
        for side in SIDES {
            let tree = dock.layout(side);
            if tree.is_some_and(|tree| tree.panels().next().is_none()) {
                dock.remove_dock(side, window, cx);
            }
        }
    });
}

pub(super) const SIDES: [DockPlacement; 3] = [
    DockPlacement::Left,
    DockPlacement::Right,
    DockPlacement::Bottom,
];

pub fn focus_tool<T: Tool>(window: &mut Window, cx: &mut App) {
    if let Some(panel) = shown::<T>(cx) {
        let handle = Focusable::focus_handle(&panel, cx);
        window.focus(&handle, cx);
    }
}

impl<T: Tool> EventEmitter<PanelEvent> for ToolPanel<T> {}

impl<T: Tool> Focusable for ToolPanel<T> {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.tool.focus_handle(cx)
    }
}

impl<T: Tool> BasePanel for ToolPanel<T> {
    fn panel_name(&self) -> &'static str {
        T::ID
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let _ = cx.remove_global::<Shown<T>>();
    }
}

impl<T: Tool> Panel for ToolPanel<T> {
    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    /// Dragging the tab does the same.
    fn dropdown_menu(
        &mut self,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let id = PanelId::from(cx.entity_id());
        let menu = [
            ("Move to the left", DockPlacement::Left),
            ("Move to the right", DockPlacement::Right),
            ("Move to the bottom", DockPlacement::Bottom),
        ]
        .into_iter()
        .fold(menu, |menu, (title, side)| {
            menu.item(PopupMenuItem::new(title).on_click(move |_, window, cx| {
                move_to(id, side, Some(T::SIZE), window, cx);
            }))
        });
        groups::zoom_entry(id, menu, cx).item(PopupMenuItem::new("Hide").on_click(
            move |_, window, cx| {
                super::dock(cx).update(cx, |dock, cx| hide_dock_of(dock, id, window, cx));
            },
        ))
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl<T: Tool> Render for ToolPanel<T> {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.tool.clone())
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{App, TestAppContext, Window, base::dock::DockPlacement};
    use otterbase_store::Store;

    use super::{PanelId, SIDES, move_to, shown};
    use crate::{
        features::{object_tree::ObjectTree, snippets::panel::SavedQueries},
        registry::commands,
        shell,
        tests::TestApp,
    };

    /// The side it is on, and whether that is open.
    fn side(cx: &App) -> Option<(DockPlacement, bool)> {
        let id = PanelId::from(shown::<ObjectTree>(cx)?.entity_id());
        let dock = shell::dock(cx).read(cx);
        let mut sides = SIDES.into_iter().filter(|side| {
            let tree = dock.layout(*side);
            tree.is_some_and(|tree| tree.find_panel_node(id).is_some())
        });
        sides.next().map(|side| (side, dock.is_dock_open(side)))
    }

    #[gpui_kit::test]
    fn a_panel_stays_where_it_was_moved(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        assert_eq!(
            app.update(|_, cx| side(cx)),
            Some((DockPlacement::Left, true))
        );
        app.update(|window, cx| {
            let id = PanelId::from(shown::<ObjectTree>(cx).unwrap().entity_id());
            move_to(id, DockPlacement::Right, None, window, cx);
        });
        let right = Some((DockPlacement::Right, true));
        assert_eq!(app.update(|_, cx| side(cx)), right);
        // The side it left is gone once the last one has left.
        app.update(|_, cx| assert!(shell::dock(cx).read(cx).has_dock(DockPlacement::Left)));
        app.update(|window, cx| {
            let id = PanelId::from(shown::<SavedQueries>(cx).unwrap().entity_id());
            move_to(id, DockPlacement::Bottom, None, window, cx);
        });
        app.update(|_, cx| assert!(!shell::dock(cx).read(cx).has_dock(DockPlacement::Left)));

        let store = app.quit();
        let mut app = TestApp::start(store, &mut cx.new_app());
        assert_eq!(app.update(|_, cx| side(cx)), right);
        // Its command opens that side again.
        app.update(|window, cx| {
            shell::dock(cx).update(cx, |dock, cx| {
                dock.toggle_dock(DockPlacement::Right, window, cx);
            });
        });
        app.update(shell::show_tool::<ObjectTree>);
        assert_eq!(app.update(|_, cx| side(cx)), right);

        app.update(|window, cx| commands::run("layout.reset", window, cx));
        assert_eq!(
            app.update(|_, cx| side(cx)),
            Some((DockPlacement::Left, true))
        );
        app.update(|_, cx| assert!(!shell::dock(cx).read(cx).has_dock(DockPlacement::Right)));
    }

    #[gpui_kit::test]
    fn everything_goes_back_to_its_area(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        for text in ["one", "two"] {
            app.press("ctrl-t");
            app.input(text);
        }
        let add = |id: PanelId, side, window: &mut Window, cx: &mut App| {
            shell::dock(cx).update(cx, |dock, cx| {
                let panel = dock.panel(id).unwrap().clone();
                dock.add_panel_view(panel, side, None, window, cx);
            });
        };
        app.update(|window, cx| {
            let tree = PanelId::from(shown::<ObjectTree>(cx).unwrap().entity_id());
            add(tree, DockPlacement::Center, window, cx);
        });
        assert_eq!(
            app.update(|_, cx| side(cx)),
            Some((DockPlacement::Left, true))
        );
        app.update(|window, cx| {
            let tab = shell::documents(cx).read(cx).active_tab().unwrap();
            add(tab.entity_id().into(), DockPlacement::Left, window, cx);
        });
        app.update(|_, cx| {
            assert_eq!(shell::contents(cx).len(), 2);
            let dock = shell::dock(cx).read(cx);
            let count = |side| dock.layout(side).map_or(0, |tree| tree.panels().count());
            assert_eq!(count(DockPlacement::Center), 2);
            assert_eq!(count(DockPlacement::Left), 2);
        });
    }
}
