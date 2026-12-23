use gpui_kit::{component::status_bar::StatusBar, prelude::*, *};

use crate::registry::{Registry, Side};

pub fn status_bar(window: &mut Window, cx: &mut App) -> impl IntoElement {
    let items = Registry::global(cx).status.clone();
    let mut bar = StatusBar::new().h_7().flex_shrink_0();
    for item in items {
        if let Some(element) = (item.render)(window, cx) {
            let element = div().id(item.id).min_w_0().child(element);
            bar = match item.side {
                Side::Left => bar.left(element),
                Side::Right => bar.right(element),
            };
        }
    }
    bar
}
