use std::time::Duration;

use gpui_kit::{
    base::dock::{DockEvent, DockPlacement, DragPanel},
    component::{
        ActiveTheme as _, WindowExt as _,
        button::Button,
        dock::{DockSkin, PanelStyle},
        h_flex,
        menu::AppMenuBar,
        notification::{Notification, NotificationType},
        v_flex,
    },
    prelude::*,
    *,
};

use super::{
    Documents, Shell, document_tab, documents, layout, status_bar::status_bar, tool_panel,
};
use crate::{
    registry::{Registry, RunCommand, commands},
    state::{
        State,
        notices::{Level, Notice},
    },
    ui,
};

const SAVE_LAYOUT_AFTER: Duration = Duration::from_millis(500);
/// A little longer than the kit takes.
const DIALOG_CLOSES_IN: Duration = Duration::from_millis(400);

/// The root view of the main window.
pub struct Workspace {
    menu_bar: Entity<AppMenuBar>,
    /// The state the menus were built with.
    enabled: Vec<bool>,
    focus_handle: FocusHandle,
    save_layout: Task<()>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (dock, skin) = DockSkin::dock_area("main", None, window, cx);
        skin.set_panel_style(PanelStyle::TabBar, cx);
        skin.set_close_button_visible(true, cx);
        let documents = cx.new(|_| Documents::new());
        cx.set_global(Shell {
            dock: dock.clone(),
            documents: documents.clone(),
            window: window.window_handle(),
        });

        base::dock::register_panel(cx, document_tab::PANEL, |context, window, cx| {
            documents::restore(document_tab::document_id(context.state()), window, cx)
        });
        for tool in Registry::global(cx).tools.clone() {
            (tool.register)(cx);
        }
        commands::set_menus(cx);

        cx.subscribe_in(&dock, window, |this, _, event, window, cx| {
            if matches!(event, DockEvent::LayoutChanged) {
                this.save_layout_soon(cx);
                window.defer(cx, tool_panel::tidy);
            }
        })
        .detach();
        let state = State::global(cx);
        let (connections, catalogs) = (state.connections.clone(), state.catalogs.clone());
        let (jobs, notices) = (state.jobs.clone(), state.notices.clone());
        // Menus and the status bar show parts of these.
        cx.subscribe(&documents, |_, _, _, cx| cx.notify()).detach();
        cx.subscribe(&connections, |_, _, _, cx| cx.notify())
            .detach();
        cx.subscribe(&catalogs, |_, _, _, cx| cx.notify()).detach();
        cx.subscribe(&jobs, |_, _, _, cx| cx.notify()).detach();
        cx.subscribe_in(&notices, window, |_, _, notice, window, cx| {
            window.push_notification(notification(notice), cx);
        })
        .detach();
        // Shortcuts only reach the window's handler from inside it.
        cx.on_focus_lost(window, |this, window, cx| {
            let near = window.focus_lost_restore_target(cx);
            if near.is_some_and(|near| this.focus_handle.contains(&near, window)) {
                return this.focus_handle.focus(window, cx);
            }
            // A dialog closes. Once it is gone, it gives the focus back to
            // where it was, but only if nobody else took it.
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(DIALOG_CLOSES_IN).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if window.focused(cx).is_none() {
                        this.focus_handle.focus(window, cx);
                    }
                });
            })
            .detach();
        })
        .detach();
        // While a dialog closes, nothing has the focus, and a menu that was
        // opened in that moment has nowhere to send its command to: neither
        // reaches the handler inside this view. What nobody took ends up here.
        let handle = window.window_handle();
        App::on_action(cx, move |action: &RunCommand, cx| {
            let id = action.id;
            // The window is busy with handing out the action.
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    if !window.has_active_dialog(cx) {
                        commands::run(id, window, cx);
                    }
                });
            });
        });
        // Closing the window drops this view before the app quits.
        App::on_app_quit(cx, |cx| {
            save_everything(cx);
            // Leaves no tunnel behind.
            State::global(cx).core.shut_down();
            async {}
        })
        .detach();

        window.on_window_should_close(cx, |window, cx| {
            documents::may_quit(|_, cx| cx.quit(), window, cx)
        });

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self {
            menu_bar: AppMenuBar::new(cx),
            enabled: commands::enabled(cx),
            focus_handle,
            save_layout: Task::ready(()),
        }
    }

    fn save_layout_soon(&mut self, cx: &mut Context<Self>) {
        // Until the saved layout is back, there is nothing worth saving.
        if !super::documents(cx).read(cx).is_ready() {
            return;
        }
        self.save_layout = cx.spawn(async move |_, cx| {
            cx.background_executor().timer(SAVE_LAYOUT_AFTER).await;
            cx.update(layout::save);
        });
    }

    /// Menus can't ask whether a command is enabled when they open, so they
    /// are built again whenever that changes.
    fn update_menus(&mut self, cx: &mut Context<Self>) {
        let enabled = commands::enabled(cx);
        if enabled != self.enabled {
            self.enabled = enabled;
            commands::set_menus(cx);
            let menu_bar = self.menu_bar.clone();
            cx.defer(move |cx| menu_bar.update(cx, |menu_bar, cx| menu_bar.reload(cx)));
        }
    }
}

fn save_everything(cx: &mut App) {
    if super::documents(cx).read(cx).is_ready() {
        documents::save_all(cx);
        layout::save(cx);
    }
    // The only place where waiting for the disk is right.
    let _ = State::global(cx).store.flush().recv_blocking();
}

fn notification(notice: &Notice) -> Notification {
    let kind = match notice.level {
        Level::Info => NotificationType::Info,
        Level::Error => NotificationType::Error,
    };
    Notification::new()
        .with_type(kind)
        .title(notice.title.clone())
        // An empty one would still take up a line.
        .when(!notice.message.is_empty(), |it| {
            it.message(notice.message.clone())
        })
        // An error may take longer to read than the usual few seconds.
        .autohide(notice.level != Level::Error)
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_menus(cx);
        let documents = super::documents(cx).read(cx);
        let empty = documents.is_ready() && documents.is_empty();
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_action(|action: &RunCommand, window, cx| commands::run(action.id, window, cx))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .drag_over::<ExternalPaths>(|this, _, _, cx| this.bg(cx.theme().drop_target))
            .on_drop(|paths: &ExternalPaths, window, cx| {
                for open in cx.global::<Registry>().files.clone() {
                    open(paths.paths(), window, cx);
                }
            })
            .child(ui::menus::scrollbars())
            // macOS shows the menus at the top of the screen.
            .when(!cfg!(target_os = "macos"), |this| {
                this.child(
                    h_flex()
                        .h_8()
                        .flex_shrink_0()
                        .px_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(self.menu_bar.clone()),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(super::dock(cx))
                    .children(tool_panel::SIDES.map(|side| edge(side, cx)))
                    .when(empty, |this| this.child(no_tabs(cx))),
            )
            .child(status_bar(window, cx))
    }
}

/// Where a tool can be dropped to move it to that side of the window.
fn edge(side: DockPlacement, cx: &App) -> impl IntoElement + use<> {
    const WIDTH: Pixels = px(28.);
    let color = cx.theme().drop_target;
    let edge = div().absolute();
    let edge = match side {
        DockPlacement::Left => edge.left_0().top_0().bottom_0().w(WIDTH),
        DockPlacement::Right => edge.right_0().top_0().bottom_0().w(WIDTH),
        _ => edge.bottom_0().left(WIDTH).right(WIDTH).h(WIDTH),
    };
    edge.can_drop(|drag, _, cx| {
        let id = drag.downcast_ref::<DragPanel>().map(DragPanel::panel);
        let dock = super::dock(cx).read(cx);
        let panel = id.and_then(|id| dock.panel(id));
        panel.is_some_and(|panel| panel.panel_name(cx) != document_tab::PANEL)
    })
    .drag_over::<DragPanel>(move |this, _, _, _| this.bg(color))
    .on_drop(move |drag: &DragPanel, window, cx| {
        tool_panel::move_to(drag.panel(), side, None, window, cx);
    })
}

/// Shown over the empty middle of the dock.
fn no_tabs(cx: &App) -> impl IntoElement {
    let [left, right, bottom] = layout::insets(cx);
    v_flex()
        .absolute()
        .top_0()
        .left(left)
        .right(right)
        .bottom(bottom)
        .items_center()
        .justify_center()
        .gap_3()
        .text_color(cx.theme().muted_foreground)
        .child("No open tabs")
        .child(
            Button::new("new-query")
                .label("New query")
                .outline()
                .on_click(|_, window, cx| commands::run("query.new", window, cx)),
        )
}
