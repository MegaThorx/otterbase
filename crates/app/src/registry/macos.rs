//! What every app on macOS has: a menu with its own name, one for editing, and
//! their shortcuts.

use gpui_kit::{
    App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions,
    base::input::{Copy, Cut, Paste, Redo, SelectAll, Undo},
};

use super::commands::RunCommand;

actions!(otterbase, [Hide, HideOthers, ShowAll]);

pub fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
    ]);
}

pub fn listen(cx: &mut App) {
    App::on_action(cx, |_: &Hide, cx| cx.hide());
    App::on_action(cx, |_: &HideOthers, cx| cx.hide_other_apps());
    App::on_action(cx, |_: &ShowAll, cx| cx.unhide_other_apps());
}

/// Moves “Settings” and “Quit” to where they belong here.
pub fn menus(ours: [Menu; 6]) -> Vec<Menu> {
    let run = |title: &'static str, id| MenuItem::action(title, RunCommand { id });
    let app = Menu::new("Otterbase").items([
        run("Settings…", "settings.open"),
        MenuItem::separator(),
        MenuItem::os_submenu("Services", SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action("Hide Otterbase", Hide),
        MenuItem::action("Hide Others", HideOthers),
        MenuItem::action("Show All", ShowAll),
        MenuItem::separator(),
        run("Quit Otterbase", "app.quit"),
    ]);
    let edit = Menu::new("Edit").items([
        MenuItem::os_action("Undo", Undo, OsAction::Undo),
        MenuItem::os_action("Redo", Redo, OsAction::Redo),
        MenuItem::separator(),
        MenuItem::os_action("Cut", Cut, OsAction::Cut),
        MenuItem::os_action("Copy", Copy, OsAction::Copy),
        MenuItem::os_action("Paste", Paste, OsAction::Paste),
        MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
    ]);
    let is_moved = |item: &MenuItem| {
        let MenuItem::Action { action, .. } = item else {
            return false;
        };
        ["settings.open", "app.quit"]
            .iter()
            .any(|id| action.partial_eq(&RunCommand { id }))
    };
    let mut menus = vec![app];
    for mut menu in ours {
        menu.items.retain(|item| !is_moved(item));
        // No line is left with nothing on one side of it.
        let is_line = |item: &MenuItem| matches!(item, MenuItem::Separator);
        menu.items.dedup_by(|a, b| is_line(a) && is_line(b));
        while menu.items.last().is_some_and(is_line) {
            menu.items.pop();
        }
        if menu.items.first().is_some_and(is_line) {
            menu.items.remove(0);
        }
        menus.push(menu);
    }
    // After “File”, as everywhere.
    menus.insert(2, edit);
    menus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_and_quit_move() {
        let run = |id| MenuItem::action("x", RunCommand { id });
        let ours = ["File", "View", "Connection", "Query", "Data", "Window"].map(|name| {
            Menu::new(name).items([
                run("a"),
                MenuItem::separator(),
                run("settings.open"),
                MenuItem::separator(),
                run("app.quit"),
            ])
        });
        let menus = menus(ours);
        let names: Vec<_> = menus.iter().map(|menu| menu.name.to_string()).collect();
        assert_eq!(names[..4], ["Otterbase", "File", "Edit", "View"]);
        assert_eq!(names.len(), 8);
        assert_eq!(menus[1].items.len(), 1);
        assert_eq!(menus[2].items.len(), 7);
    }
}
