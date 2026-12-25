//! The list of tables at the left of a page. Each can be ticked, and one is
//! selected.

use std::ops::Range;

use gpui_kit::{
    assets::IconName,
    base::actions::{SelectDown, SelectUp},
    component::{Icon, checkbox::Checkbox, h_flex, scroll::ScrollableElement as _},
    prelude::*,
    *,
};

use crate::ui::{ActiveLook as _, Letters as _, size};

const ROW_HEIGHT: f32 = 32.;

/// What the list needs to stay where it is.
pub struct ListPlace {
    pub scroll: UniformListScrollHandle,
    pub focus: FocusHandle,
}

impl ListPlace {
    pub fn new(cx: &mut App) -> Self {
        Self {
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }
}

/// A page with such a list.
pub trait TableList: Render {
    /// What the box of a table does: `Compare`, `Copy`.
    const VERB: &'static str;

    /// How tall a row is.
    const HEIGHT: f32 = ROW_HEIGHT;

    fn place(&self) -> &ListPlace;
    fn count(&self) -> usize;
    fn label(&self, ix: usize) -> String;
    fn is_on(&self, ix: usize) -> bool;
    fn selected_ix(&self) -> Option<usize>;
    /// Stands at the right of a row.
    fn news(&self, ix: usize, cx: &App) -> AnyElement;
    fn select(&mut self, ix: usize, cx: &mut Context<Self>);
    fn tick(&mut self, ix: usize, cx: &mut Context<Self>);
}

fn pick<T: TableList>(this: &mut T, ix: usize, cx: &mut Context<T>) {
    if ix < this.count() {
        this.select(ix, cx);
        let scroll = &this.place().scroll;
        scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
    }
}

fn step<T: TableList>(this: &mut T, by: isize, cx: &mut Context<T>) {
    let last = this.count().saturating_sub(1);
    let at = this.selected_ix();
    let ix = at.map_or(0, |at| at.saturating_add_signed(by).min(last));
    pick(this, ix, cx);
}

/// What always stays of the name of a table.
pub const NAME: f32 = 80.;

fn row<T: TableList>(this: &T, ix: usize, cx: &mut Context<T>) -> AnyElement {
    let label = this.label(ix);
    let look = *cx.look();
    let is_selected = this.selected_ix() == Some(ix);
    h_flex()
        .id(ix)
        .test_support()
        .role(Role::ListItem)
        .aria_label(label.clone())
        .aria_selected(is_selected)
        .h(size(T::HEIGHT))
        .w_full()
        .px(size(10.))
        .gap(size(9.))
        .rounded(size(10.))
        .body()
        .when(is_selected, |this| this.bg(look.chosen))
        .when(!is_selected, |this| {
            this.hover(move |this| this.bg(look.chosen.opacity(0.35)))
        })
        .child(
            Checkbox::new(("table", ix))
                .tab_stop(false)
                .accessibility_label(format!("{} {label}", T::VERB))
                .checked(this.is_on(ix))
                .on_click(cx.listener(move |this, _, _, cx| this.tick(ix, cx))),
        )
        .child(
            Icon::new(IconName::Table2)
                .size(size(15.))
                .flex_shrink_0()
                .text_color(look.rows),
        )
        .child(div().flex_1().min_w(size(NAME)).truncate().child(label))
        .child(this.news(ix, cx))
        .on_mouse_down(MouseButton::Left, {
            let this = cx.weak_entity();
            move |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.place().focus.focus(window, cx);
                    pick(this, ix, cx);
                });
            }
        })
        .into_any_element()
}

/// `nothing` stands there instead of an empty list.
pub fn table_list<T: TableList>(
    this: &T,
    nothing: &'static str,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let quiet = cx.look().quiet;
    let ListPlace { scroll, focus } = this.place();
    let list = uniform_list(
        "tables",
        this.count(),
        cx.processor(|this: &mut T, range: Range<usize>, _, cx| {
            let range = range.start.min(this.count())..range.end.min(this.count());
            range.map(|ix| row(this, ix, cx)).collect::<Vec<_>>()
        }),
    )
    .track_scroll(scroll)
    .size_full();
    let nothing =
        (this.count() == 0).then(|| div().p(size(12.)).body().text_color(quiet).child(nothing));
    div()
        .id("table-list")
        .key_context("Tree")
        .track_focus(focus)
        .relative()
        .flex_1()
        .min_h_0()
        .on_action(cx.listener(|this, _: &SelectUp, _, cx| step(this, -1, cx)))
        .on_action(cx.listener(|this, _: &SelectDown, _, cx| step(this, 1, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            let keys = &event.keystroke;
            if keys.modifiers.modified() {
                return;
            }
            match keys.key.as_str() {
                "space" => {
                    if let Some(ix) = this.selected_ix() {
                        this.tick(ix, cx);
                    }
                }
                "home" => pick(this, 0, cx),
                "end" => pick(this, this.count().saturating_sub(1), cx),
                _ => return,
            }
            cx.stop_propagation();
        }))
        .children(nothing)
        .child(list)
        .vertical_scrollbar(scroll)
}
