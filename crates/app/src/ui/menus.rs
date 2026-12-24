//! What all menus have in common, wherever they open: the menu bar, dropdowns,
//! and the menus of the right button.

use gpui_kit::{
    base::ScrollbarMode,
    component::{ActiveTheme as _, menu::PopupMenu},
    prelude::*,
    *,
};

/// What a menu leaves free of the height of the window.
const MARGIN: Pixels = px(40.);

/// How many menus there are. Some stay around after they were closed.
#[derive(Default)]
struct Menus(usize);

impl Global for Menus {}

/// By itself, a long menu ends at half of the window and hides the rest. Here
/// they get all the room there is.
pub fn init(cx: &mut App) {
    cx.set_global(Menus::default());
    cx.observe_new::<PopupMenu>(|menu, window, cx| {
        let Some(window) = window else { return };
        // Also the one below, which only lends its place.
        if menu.is_empty() {
            return;
        }
        cx.global_mut::<Menus>().0 += 1;
        cx.on_release(|_, cx| cx.global_mut::<Menus>().0 -= 1)
            .detach();
        let height = window.viewport_size().height - MARGIN;
        PopupMenu::build(window, cx, |blank, _, _| {
            let long = std::mem::replace(menu, blank);
            std::mem::replace(menu, long.scrollable(true).max_h(height))
        });
        cx.notify();
    })
    .detach();
}

/// Lets the scrollbars of whatever pops up stay in view, as nothing else says
/// that a menu goes on. Belongs before all other content of the window, whose
/// scrollbars stay as they are.
pub fn scrollbars() -> impl IntoElement {
    let usual = |cx: &mut App| {
        let mode = cx.theme().scrollbar_mode;
        set_mode(mode, cx);
    };
    let always = |cx: &mut App| {
        if cx.global::<Menus>().0 > 0 {
            set_mode(ScrollbarMode::Always, cx);
        }
    };
    div()
        .absolute()
        .child(canvas(
            move |_, _, cx| usual(cx),
            move |_, _, _, cx| usual(cx),
        ))
        // Pop-ups are drawn after everything else. This is too, but first.
        .child(deferred(canvas(
            move |_, _, cx| always(cx),
            move |_, _, _, cx| always(cx),
        )))
}

fn set_mode(mode: ScrollbarMode, cx: &mut App) {
    if base::Theme::global(cx).scrollbar.mode() != mode {
        let theme = base::Theme::global_mut(cx);
        theme.scrollbar = theme.scrollbar.clone().with_mode(mode);
    }
}
