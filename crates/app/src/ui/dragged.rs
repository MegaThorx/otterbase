use gpui_kit::{component::ActiveTheme as _, prelude::*, *};
use otterbase_core::catalog::ObjectRef;
use uuid::Uuid;

/// What is dragged when the user takes an object out of a list. An editor can
/// take [`text`](Self::text), a diagram the object itself.
#[derive(Clone, Debug)]
#[allow(dead_code, reason = "diagrams will take the object, not only its name")]
pub struct DraggedObject {
    pub connection: Uuid,
    pub object: ObjectRef,
    /// The name as it has to be written in SQL.
    pub text: SharedString,
}

/// Follows the pointer.
pub struct DragPreview(pub SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_0p5()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_sm()
            .child(self.0.clone())
    }
}
