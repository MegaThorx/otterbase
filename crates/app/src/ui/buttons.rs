//! Buttons, and choosing one of a few.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    base::{ObservedElement, TestSupportExt as _},
    component::{
        Icon, Selectable as _, Sizable as _, Size,
        button::{Button, ButtonVariants as _},
        h_flex,
        switch::Switch,
    },
    prelude::*,
    *,
};

use super::{ActiveLook as _, Letters as _, size};

/// A button without a look of its own yet, but with the right letters and
/// round ends. Say what it is with `.primary()`, `.ghost()`, or `.danger()`;
/// without, it is a plain one.
pub fn button(id: impl Into<ElementId>) -> Button {
    let mut button = Button::new(id).rounded(px(16.)).title_font();
    // The toolkit draws a line around plain ones.
    button.style().border_widths = EdgesRefinement {
        top: Some(px(0.).into()),
        right: Some(px(0.).into()),
        bottom: Some(px(0.).into()),
        left: Some(px(0.).into()),
    };
    button
}

/// Its height in bars, dialogs, and pages.
fn tall(button: Button) -> Button {
    button
        .with_size(Size::Medium)
        .h(size(32.))
        .px(size(14.))
        .flex_shrink_0()
}

/// The one thing to do here. There is only one of these at a time.
pub fn primary_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    tall(button(id).label(label)).primary()
}

pub fn plain_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    tall(button(id).label(label))
}

/// For what matters less, in bars.
pub fn ghost_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    tall(button(id).label(label)).ghost().px(size(10.))
}

/// What can't be undone. The label says what goes.
pub fn danger_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    tall(button(id).label(label)).danger()
}

/// Shows a choice, and opens a menu with the others. For lists in forms, there
/// is [`super::Choice`].
pub fn select_button(
    id: impl Into<ElementId>,
    chosen: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let mut button = button(id).with_size(Size::Medium).child(
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(size(8.))
            .justify_between()
            .child(div().min_w_0().truncate().child(chosen.into()))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(size(14.))
                    .text_color(cx.look().quiet),
            ),
    );
    button.style().text.font_family = Some(super::TEXT_FONT.into());
    button.style().text.font_weight = Some(FontWeight::NORMAL);
    button
        .rounded(px(10.))
        .h(size(32.))
        .px(size(10.))
        .flex_shrink_0()
}

/// Only an icon. The name is its tooltip, and what a screen reader says.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    name: impl Into<SharedString>,
    cx: &App,
) -> Button {
    button(id)
        .icon(Icon::new(icon).size(size(16.)))
        .tooltip(name)
        .ghost()
        .rounded(px(10.))
        .size(size(30.))
        .flex_shrink_0()
        .text_color(cx.look().quiet)
}

/// The same while what it opens is there.
pub fn icon_toggle(
    id: impl Into<ElementId>,
    icon: IconName,
    name: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> Button {
    let button = icon_button(id, icon, name, cx).selected(on);
    match on {
        true => button.text_color(cx.look().text).bg(cx.look().raised),
        false => button,
    }
}

type Pick = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Choosing one of a few that exclude each other. For more, or for long
/// names, there is [`super::Choice`].
#[derive(IntoElement)]
pub struct Segments {
    id: ElementId,
    items: Vec<SharedString>,
    chosen: Option<usize>,
    pick: Pick,
}

pub fn segments<T: Into<SharedString>>(
    id: impl Into<ElementId>,
    items: impl IntoIterator<Item = T>,
    chosen: impl Into<Option<usize>>,
    pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Segments {
    Segments {
        id: id.into(),
        items: items.into_iter().map(Into::into).collect(),
        chosen: chosen.into(),
        pick: Rc::new(pick),
    }
}

impl RenderOnce for Segments {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let look = *cx.look();
        let items = self.items.into_iter().enumerate().map(|(ix, title)| {
            let pick = self.pick.clone();
            segment(("segment", ix), title, self.chosen == Some(ix), cx)
                .on_click(move |_, window, cx| pick(ix, window, cx))
        });
        h_flex()
            .id(self.id)
            .role(Role::TabList)
            .flex_shrink_0()
            .gap(size(2.))
            .p(size(3.))
            .rounded(size(13.))
            .bg(look.field)
            .children(items)
    }
}

/// A part of its own that tests and the driver can find.
pub type Observed = ObservedElement<Stateful<Div>>;

/// One entry of a [`segments`], for places that build their own row of them.
pub fn segment(id: impl Into<ElementId>, title: SharedString, chosen: bool, cx: &App) -> Observed {
    let look = *cx.look();
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Tab)
        .aria_label(title.clone())
        .aria_selected(chosen)
        .h(size(26.))
        .px(size(12.))
        .gap(size(6.))
        .flex_shrink_0()
        .rounded(size(10.))
        .title_font()
        .body()
        .whitespace_nowrap()
        .text_color(if chosen { look.text } else { look.quiet })
        .when(chosen, |this| this.bg(look.raised))
        .when(!chosen, |this| {
            this.hover(move |this| this.text_color(look.text).bg(look.raised.opacity(0.5)))
        })
        .child(title)
}

/// Something that is on or off, and takes effect at once.
#[allow(dead_code, reason = "for the pages")]
pub fn toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .gap(size(10.))
        .body()
        .child(
            Switch::new(id)
                .checked(on)
                .accessibility_label(label)
                .on_click(move |on, window, cx| change(*on, window, cx)),
        )
        .child(label)
}
