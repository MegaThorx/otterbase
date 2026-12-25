//! The buttons that float above a picture, for how large it is.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{button::Button, h_flex},
    prelude::*,
    *,
};

use crate::ui::{self, ActiveLook as _, size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    Out,
    /// As large as it is.
    Full,
    In,
    /// So that everything is in view.
    Fit,
}

/// At the bottom of what is around it, in the middle. `scale` is left out
/// where it would say nothing.
pub fn zoom_buttons(
    scale: impl Into<Option<f32>>,
    run: impl Fn(Zoom, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let run = Rc::new(run);
    let on = |button: Button, zoom: Zoom| {
        let run = run.clone();
        let button = button.text_color(cx.look().text);
        button.on_click(move |_, window, cx| run(zoom, window, cx))
    };
    let buttons = h_flex()
        .occlude()
        .p(size(4.))
        .gap(size(2.))
        .rounded(size(20.))
        .bg(cx.look().raised)
        .shadow_md()
        .child(on(
            ui::icon_button("zoom-out", IconName::Minus, "Zoom out", cx),
            Zoom::Out,
        ))
        .children(scale.into().map(|scale| {
            let percent = format!("{:.0} %", scale * 100.);
            let button = ui::ghost_button("full-size", percent).px(size(4.));
            on(button.min_w(size(52.)).tooltip("Back to 100 %"), Zoom::Full)
        }))
        .child(on(
            ui::icon_button("zoom-in", IconName::Plus, "Zoom in", cx),
            Zoom::In,
        ))
        .child(on(
            ui::ghost_button("fit", "Fit").tooltip("Show everything"),
            Zoom::Fit,
        ));
    h_flex()
        .absolute()
        .bottom(size(16.))
        .left_0()
        .right_0()
        .justify_center()
        .child(buttons)
}
