use std::sync::Arc;

use gpui_kit::{
    base::dock::{Panel as BasePanel, PanelEvent, PanelView, register_panel},
    component::dock::{Panel, panel_handle},
    prelude::*,
    *,
};

use crate::registry::Tool;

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
    dock.update(cx, |dock, cx| {
        if !dock.is_dock_open(T::PLACEMENT) {
            dock.toggle_dock(T::PLACEMENT, window, cx);
        }
    });
}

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
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        T::TITLE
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
