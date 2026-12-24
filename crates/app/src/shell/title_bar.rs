//! The bar at the top of the window: the menu behind the otter, the
//! connection, the way to everything else, and the buttons of the window.

use gpui_kit::{
    assets::IconName,
    component::{
        Icon, Sizable as _, TitleBar, button::ButtonVariants as _, h_flex, menu::DropdownMenu as _,
    },
    prelude::*,
    *,
};

use super::documents;
use crate::{
    registry::{Registry, commands},
    ui::{
        self, ActiveLook as _, Letters as _,
        menus::{self, Entry},
        size,
    },
};

pub const HEIGHT: f32 = 48.;

/// Redrawn only when something on it changes.
pub struct Top;

impl Render for Top {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = Registry::global(cx).title.clone();
        let items: Vec<_> = items
            .into_iter()
            .filter_map(|item| item(window, cx))
            .collect();
        let look = *cx.look();
        TitleBar::new()
            .h(size(HEIGHT))
            .border_b_0()
            .bg(look.window)
            // As the user may have to be asked first.
            .on_close_window(|_, window, cx| {
                if documents::may_quit(|_, cx| cx.quit(), window, cx) {
                    cx.quit();
                }
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(size(10.))
                    // macOS has the menus at the top of the screen.
                    .when(!cfg!(target_os = "macos"), |this| this.child(main_menu(cx)))
                    .children(items),
            )
            .child(go_to(cx))
            // As much room as on the left, so that the field is in the middle.
            .child(div().flex_1().min_w_0())
    }
}

fn main_menu(cx: &App) -> impl IntoElement + use<> {
    ui::button("main-menu")
        .ghost()
        .h(size(36.))
        .px(size(4.))
        .accessibility_label("Main menu")
        .child(
            h_flex()
                .gap(size(6.))
                .child(img("otters/head.svg").size(size(28.)))
                .child(
                    Icon::new(IconName::ChevronDown)
                        .xsmall()
                        .text_color(cx.look().quiet),
                ),
        )
        .dropdown_menu(|menu, window, cx| {
            let entries = commands::MAIN_MENU.iter().zip(["new", "settings", "quit"]);
            let entries = entries
                .flat_map(|(ids, group)| ids.iter().filter_map(|id| Entry::command(id, group, cx)))
                .collect();
            menus::fill(menu.min_w(px(230.)), entries, window, cx)
        })
}

/// Looks like a field, and opens the search for objects and commands.
fn go_to(cx: &App) -> impl IntoElement + use<> {
    let look = *cx.look();
    h_flex()
        .id("go-to")
        .test_support()
        .role(Role::Button)
        .aria_label("Go to an object or run a command")
        .occlude()
        .flex_shrink(1.)
        .min_w_0()
        .w(size(420.))
        // As wide as the buttons of the window, which are at the other side.
        .when(!cfg!(target_os = "macos"), |this| this.ml(size(105.)))
        .h(size(32.))
        .pl(size(12.))
        .pr(size(6.))
        .gap(size(10.))
        .rounded(size(16.))
        .bg(look.field)
        .body()
        .text_color(look.quiet)
        .cursor_text()
        .hover(move |this| this.text_color(look.text))
        .child(Icon::new(IconName::Search).size(size(16.)).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child("Go to an object or run a command"),
        )
        .children(ui::keys_of("finder.objects", cx))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(|_, window, cx| commands::run("finder.objects", window, cx))
}
