//! Creating, renaming, and removing folders.

use gpui_kit::{
    component::{
        WindowExt as _,
        input::{Input, InputState},
    },
    prelude::*,
    *,
};
use otterbase_store::Folder;
use uuid::Uuid;

use crate::{state::State, ui};

pub fn add(parent: Option<Uuid>, window: &mut Window, cx: &mut App) {
    let folder = Folder {
        id: Uuid::new_v4(),
        parent,
        name: String::new(),
    };
    ask_name("New folder", "Create", folder, window, cx);
}

pub fn rename(id: Uuid, window: &mut Window, cx: &mut App) {
    let folder = State::global(cx).connections.read(cx).folder(id).cloned();
    if let Some(folder) = folder {
        ask_name("Rename folder", "Rename", folder, window, cx);
    }
}

/// What is in it moves up, so nothing is lost and nobody has to be asked.
pub fn remove(id: Uuid, cx: &mut App) {
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| connections.remove_folder(id, cx));
}

fn ask_name(
    title: &'static str,
    ok: &'static str,
    folder: Folder,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Name")
            .default_value(folder.name.clone())
    });
    let name = input.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let (entered, folder) = (input.clone(), folder.clone());
        dialog
            .title(title)
            .w(px(380.))
            .child(Input::new(&input).aria_label("Name of the folder"))
            .footer(ui::dialog_footer(ok))
            .on_ok(move |_, _, cx| {
                let name = entered.read(cx).value().trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                let folder = Folder {
                    name,
                    ..folder.clone()
                };
                let connections = State::global(cx).connections.clone();
                connections.update(cx, |connections, cx| connections.save_folder(folder, cx));
                true
            })
    });
    name.update(cx, |name, cx| name.focus(window, cx));
    ui::hold_focus(window, cx);
}
