//! A form that is too long for a dialog. It comes in from the right, and what
//! it is about stays in view on the left.

use std::rc::Rc;

use gpui_kit::{
    component::{
        WindowExt as _,
        dialog::{Dialog, DialogAction, DialogId},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex, window_paddings,
    },
    prelude::*,
    *,
};

use super::{ActiveLook as _, Letters as _, size};

type Ok = Rc<dyn Fn(&mut Window, &mut App) -> bool>;
type Part = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// How wide a drawer usually is.
const WIDTH: f32 = 820.;
/// The toolkit keeps this distance from the edge of the window.
const MARGIN: Pixels = px(16.);

/// What is in a drawer. The parts are drawn again whenever something changes.
#[derive(Clone)]
pub struct Drawer {
    title: SharedString,
    about: SharedString,
    width: f32,
    body: Part,
    left: Option<Part>,
    right: Option<Part>,
    above: Option<Part>,
    is_sticky: bool,
    ok: Option<Ok>,
    stays: bool,
}

impl Drawer {
    pub fn new<E: IntoElement>(
        title: impl Into<SharedString>,
        body: impl Fn(&mut Window, &mut App) -> E + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            about: SharedString::default(),
            width: WIDTH,
            body: Rc::new(move |window, cx| body(window, cx).into_any_element()),
            left: None,
            right: None,
            above: None,
            is_sticky: false,
            ok: None,
            stays: false,
        }
    }

    /// What it is about, next to the title, such as a table.
    pub fn about(mut self, about: impl Into<SharedString>) -> Self {
        self.about = about.into();
        self
    }

    #[allow(dead_code, reason = "for the pages")]
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// What stands at the bottom left, such as a check to be made first.
    pub fn left<E: IntoElement>(
        mut self,
        part: impl Fn(&mut Window, &mut App) -> E + 'static,
    ) -> Self {
        self.left = Some(Rc::new(move |window, cx| {
            part(window, cx).into_any_element()
        }));
        self
    }

    /// The buttons at the bottom right, see [`drawer_buttons`]. The main
    /// one is the last.
    pub fn buttons<E: IntoElement>(
        mut self,
        part: impl Fn(&mut Window, &mut App) -> E + 'static,
    ) -> Self {
        self.right = Some(Rc::new(move |window, cx| {
            part(window, cx).into_any_element()
        }));
        self
    }

    /// What stands above the buttons and is always in view, such as what is
    /// wrong.
    pub fn above_buttons(
        mut self,
        part: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.above = Some(Rc::new(part));
        self
    }

    /// A stray click next to it doesn't throw away what was typed.
    pub fn sticky(mut self) -> Self {
        self.is_sticky = true;
        self
    }

    /// What Enter does. The drawer closes if this returns true.
    pub fn on_ok(mut self, ok: impl Fn(&mut Window, &mut App) -> bool + 'static) -> Self {
        self.ok = Some(Rc::new(ok));
        self
    }

    /// A click next to it doesn't close it, for when much is typed into it.
    pub fn stays(mut self) -> Self {
        self.stays = true;
        self
    }
}

/// “Cancel” and what the drawer is for. The right button does what Enter does.
pub fn drawer_buttons(ok: impl Into<SharedString>) -> impl IntoElement {
    h_flex()
        .gap(size(8.))
        .child(
            super::plain_button("cancel", "Cancel").on_click(|_, window, cx| {
                window.close_dialog(cx);
            }),
        )
        .child(DialogAction::new().child(super::primary_button("ok", ok)))
}

/// Opens it above everything else. Escape, a click next to it, and
/// `window.close_dialog(cx)` close it, see also [`Drawer::stays`].
pub fn open_drawer(drawer: Drawer, window: &mut Window, cx: &mut App) -> DialogId {
    window.open_dialog(cx, move |dialog, window, cx| {
        draw(&drawer, dialog, window, cx)
    })
}

/// How large the window is without the shadow that it draws around itself.
pub fn room(window: &Window) -> Size<Pixels> {
    let around = window_paddings(window);
    let whole = window.viewport_size();
    gpui_kit::size(
        whole.width - around.left - around.right,
        whole.height - around.top - around.bottom,
    )
}

fn draw(drawer: &Drawer, dialog: Dialog, window: &mut Window, cx: &mut App) -> Dialog {
    let look = *cx.look();
    let room = room(window);
    let width = size(drawer.width).to_pixels(window.rem_size());
    let width = width.min(room.width - MARGIN * 2.);
    let height = room.height - MARGIN * 2.;
    let title = h_flex()
        .flex_shrink_0()
        .items_baseline()
        .pt(size(20.))
        .pb(size(12.))
        .px(size(24.))
        // The cross is there.
        .pr(size(56.))
        .gap(size(12.))
        .child(div().page_title().child(drawer.title.clone()))
        .child(
            div()
                .min_w_0()
                .truncate()
                .body()
                .text_color(look.quiet)
                .child(drawer.about.clone()),
        );
    let body = div()
        .id("drawer")
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .child(
            div()
                .px(size(24.))
                .pb(size(20.))
                .child((drawer.body)(window, cx)),
        );
    let left = drawer.left.as_ref().map(|part| part(window, cx));
    let right = drawer.right.as_ref().map(|part| part(window, cx));
    let above = drawer.above.as_ref().map(|part| part(window, cx));
    let has_bottom = left.is_some() || right.is_some();
    let bottom = h_flex()
        .flex_shrink_0()
        .py(size(14.))
        .px(size(24.))
        .gap(size(8.))
        .bg(look.window)
        .rounded_b(size(20.))
        .children(left)
        .child(super::gap())
        .children(right);
    let ok = drawer.ok.clone();
    dialog
        .overlay_closable(!drawer.stays)
        .w(width)
        .h(height)
        .max_h(height)
        .margin_top(MARGIN)
        // By itself, a dialog is in the middle.
        .left((room.width - width) / 2. - MARGIN)
        .p_0()
        .rounded(size(20.))
        .overlay_closable(!drawer.is_sticky)
        .child(
            v_flex()
                // Without the line around it, or it would scroll as a whole.
                .h(height - px(2.))
                .child(title)
                .child(body)
                .children(above)
                .when(has_bottom, |this| this.child(bottom)),
        )
        .on_ok(move |_, window, cx| ok.as_ref().is_some_and(|ok| ok(window, cx)))
}
