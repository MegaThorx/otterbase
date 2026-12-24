//! The connection in the title bar: where the active tab works, and the way to
//! another one.

use gpui_kit::{
    AnyElement, App, Window,
    assets::IconName,
    component::{
        Icon, Sizable as _,
        button::ButtonVariants as _,
        h_flex,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};
use uuid::Uuid;

use crate::{
    features::query::QueryEditor,
    registry::{Document as _, commands},
    shell,
    state::State,
    ui::{self, ActiveLook as _, size},
};

/// Where the active tab works.
fn current(cx: &App) -> Option<Uuid> {
    match shell::active::<QueryEditor>(cx) {
        Some(editor) => editor.read(cx).connection(),
        None => State::global(cx).connections.read(cx).active(),
    }
}

pub fn render(_: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let connections = State::global(cx).connections.read(cx);
    let profile = current(cx).and_then(|id| connections.profile(id));
    let look = *cx.look();
    let name = match profile {
        Some(profile) => profile.name.clone(),
        None => "Not connected".to_owned(),
    };
    let pill = ui::button("connection")
        .ghost()
        .h(size(32.))
        .px(size(12.))
        .bg(look.sheet)
        .accessibility_label(format!("Connection: {name}"))
        .child(
            h_flex()
                .gap(size(8.))
                .child(
                    Icon::new(IconName::Database)
                        .size(size(15.))
                        .text_color(look.shortcut),
                )
                .children(
                    profile
                        .and_then(|profile| profile.color)
                        .map(|color| ui::color_dot(color, cx)),
                )
                .child(div().max_w(size(200.)).truncate().child(name))
                .children(profile.and_then(|profile| ui::environment_tag(profile.environment, cx)))
                .child(
                    Icon::new(IconName::ChevronDown)
                        .xsmall()
                        .text_color(look.quiet),
                ),
        )
        .dropdown_menu(|menu, _, cx| choices(menu, cx));
    Some(pill.into_any_element())
}

/// Every connection, so this one may be long.
fn choices(menu: PopupMenu, cx: &App) -> PopupMenu {
    let current = current(cx);
    let connections = State::global(cx).connections.read(cx);
    let profiles = connections.profiles().map(|profile| {
        let id = profile.id;
        PopupMenuItem::new(profile.name.clone())
            .checked(current == Some(id))
            .on_click(move |_, window, cx| choose(id, window, cx))
    });
    let menu = profiles.fold(menu.min_w(px(230.)), PopupMenu::item);
    let menu = match menu.is_empty() {
        true => menu,
        false => menu.separator(),
    };
    menu.item(
        PopupMenuItem::new("Add connection…")
            .on_click(|_, window, cx| commands::run("connection.add", window, cx)),
    )
}

/// A query goes on with it. Other tabs stay where they are.
fn choose(id: Uuid, window: &mut Window, cx: &mut App) {
    if let Some(editor) = shell::active::<QueryEditor>(cx) {
        return editor.update(cx, |editor, cx| editor.choose_connection(id, window, cx));
    }
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| connections.set_active(id, cx));
}
