//! Edges that can be dragged. Each has a grip in its middle at all times, so
//! that nobody has to find them by chance, and lights up under the mouse.

use std::rc::Rc;

use gpui_kit::{
    base::{self, ResizablePanelGroup, ResizeHandleContext, ResizeHandleState},
    component::dock::DockPlacement,
    prelude::*,
    *,
};

use super::{ActiveLook as _, size};

/// Panels side by side, with edges to drag between them.
pub fn h_resizable(id: impl Into<ElementId>) -> ResizablePanelGroup {
    let edge =
        |handle: &ResizeHandleContext, _: &mut Window, cx: &mut App| Some(edge(handle, true, cx));
    base::h_resizable(id).with_handle_appearance(Rc::new(edge))
}

/// The same with panels below each other.
pub fn v_resizable(id: impl Into<ElementId>) -> ResizablePanelGroup {
    let edge =
        |handle: &ResizeHandleContext, _: &mut Window, cx: &mut App| Some(edge(handle, true, cx));
    base::v_resizable(id).with_handle_appearance(Rc::new(edge))
}

/// What is drawn on such an edge. Without `line`, only the grip is there
/// until the mouse comes.
pub fn edge(handle: &ResizeHandleContext, line: bool, cx: &App) -> AnyElement {
    let look = cx.look();
    let is_idle = handle.state() == ResizeHandleState::Idle;
    let rest = if line { look.line } else { transparent_black() };
    let is_upright = handle.axis() == Axis::Horizontal;
    div()
        .flex_none()
        .relative()
        .bg(if is_idle { rest } else { look.accent })
        .map(|this| match is_upright {
            true => this.w(px(1.)).h_full(),
            false => this.h(px(1.)).w_full(),
        })
        .child(grip(
            is_upright,
            if is_idle { idle(cx) } else { look.accent },
        ))
        .into_any_element()
}

/// The color of a grip that nobody touches.
fn idle(cx: &App) -> Hsla {
    cx.look().quiet.opacity(0.55)
}

/// Centered on a line of one pixel.
fn grip(is_upright: bool, color: Hsla) -> Div {
    let pill = div().flex_none().rounded_full().bg(color);
    let place = div().absolute().flex().items_center().justify_center();
    match is_upright {
        true => place
            .top_0()
            .bottom_0()
            .left(px(-1.))
            .w(px(3.))
            .child(pill.w(px(3.)).h(size(28.))),
        false => place
            .left_0()
            .right_0()
            .top(px(-1.))
            .h(px(3.))
            .child(pill.h(px(3.)).w(size(28.))),
    }
}

/// Goes over the edge of a panel at a side of the window, which the toolkit
/// draws itself. The mouse goes through it.
pub fn side_edge(side: DockPlacement, cx: &App) -> impl IntoElement + use<> {
    const GROUP: &str = "side-edge";
    let look = *cx.look();
    let is_upright = side != DockPlacement::Bottom;
    let line = div()
        .id("line")
        .absolute()
        .bg(look.window)
        .group_hover(GROUP, move |this| this.bg(look.accent))
        .group_active(GROUP, move |this| this.bg(look.accent));
    let pill = div()
        .id("grip")
        .flex_none()
        .rounded_full()
        .bg(idle(cx))
        .group_hover(GROUP, move |this| this.bg(look.accent))
        .group_active(GROUP, move |this| this.bg(look.accent));
    let band = div()
        .id("side-edge")
        .group(GROUP)
        .absolute()
        .flex()
        .items_center();
    match side {
        DockPlacement::Left => band.right_0().justify_end(),
        DockPlacement::Right => band.left_0().justify_start(),
        _ => band
            .top_0()
            .left_0()
            .right_0()
            .h(px(5.))
            .items_start()
            .justify_center(),
    }
    .map(|band| match is_upright {
        true => band.top_0().bottom_0().w(px(5.)),
        false => band,
    })
    .child(match side {
        DockPlacement::Left => line.top_0().bottom_0().right_0().w(px(1.)),
        DockPlacement::Right => line.top_0().bottom_0().left_0().w(px(1.)),
        _ => line.left_0().right_0().top_0().h(px(1.)),
    })
    .child(match is_upright {
        true => pill.w(px(3.)).h(size(28.)),
        false => pill.h(px(3.)).w(size(28.)),
    })
}
