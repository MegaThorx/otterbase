use gpui_kit::{App, base::dock::DockPlacement};

use super::{documents, groups, notices};
use crate::registry::{Command, Menu, Place, Registry};

pub fn register(registry: &mut Registry) {
    groups::register(registry);
    notices::register(registry);
    registry.command(
        Command::new("tab.close", "Close tab", documents::close_active)
            .menu(Menu::File, "8 close")
            .shortcut("secondary-w")
            .place(documents::WITH_TAB),
    );
    registry.command(
        Command::new("app.quit", "Quit", |window, cx| {
            if documents::may_quit(|_, cx| cx.quit(), window, cx) {
                cx.quit();
            }
        })
        .menu(Menu::File, "9 quit")
        .shortcut("secondary-q"),
    );
    registry.command(
        Command::new(
            "sidebar.toggle",
            "Show or hide the sidebar",
            |window, cx| {
                super::dock(cx).update(cx, |dock, cx| {
                    dock.toggle_dock(DockPlacement::Left, window, cx);
                });
            },
        )
        .menu(Menu::View, "2 panels")
        .shortcut("secondary-b")
        .place(Place::new("With a panel on the left", has_sidebar)),
    );
}

fn has_sidebar(cx: &App) -> bool {
    super::dock(cx).read(cx).has_dock(DockPlacement::Left)
}
