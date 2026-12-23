//! Moving connections and folders with the mouse.

use gpui_kit::{
    component::{ActiveTheme as _, list::ListItem},
    prelude::*,
    *,
};
use uuid::Uuid;

use crate::{registry::TreeNode, state::State};

/// What hangs at the mouse.
#[derive(Clone)]
pub struct Dragged {
    node: TreeNode,
    label: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_sm()
            .child(self.label.clone())
    }
}

/// Lets a row be dragged, and take what is dropped on it. A folder takes it
/// in, and a connection lets it go before itself.
pub fn row(item: ListItem, node: Option<&TreeNode>, label: SharedString, cx: &App) -> ListItem {
    let Some(node @ (TreeNode::Folder(_) | TreeNode::Connection(_))) = node else {
        return item;
    };
    let highlight = cx.theme().drop_target;
    let line = cx.theme().drag_border;
    let dragged = Dragged {
        node: node.clone(),
        label,
    };
    let is_folder = matches!(node, TreeNode::Folder(_));
    let target = node.clone();
    let item = item
        .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
        .drag_over::<Dragged>(move |style, dragged, _, _| {
            match is_folder || matches!(dragged.node, TreeNode::Folder(_)) {
                true => style.bg(highlight),
                false => style.border_t_2().border_color(line),
            }
        })
        .on_drop(move |dragged: &Dragged, _, cx| drop_on(&dragged.node, &target, cx));
    let TreeNode::Folder(id) = *node else {
        return item;
    };
    // The upper edge of a folder is where another folder goes before it.
    item.relative().child(
        div()
            .id("before")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(6.))
            .can_drop(|dragged, _, _| {
                let dragged = dragged.downcast_ref::<Dragged>();
                dragged.is_some_and(|dragged| matches!(dragged.node, TreeNode::Folder(_)))
            })
            .drag_over::<Dragged>(move |style, _, _, _| style.border_t_2().border_color(line))
            .on_drop(move |dragged: &Dragged, _, cx| {
                let connections = State::global(cx).connections.read(cx);
                let parent = connections.folder(id).and_then(|f| connections.parent(f));
                move_to(&dragged.node, parent, Some(id), cx);
            }),
    )
}

/// The empty space below the rows, which is outside of all folders.
pub fn outside(element: Stateful<Div>) -> Stateful<Div> {
    element.on_drop(|dragged: &Dragged, _, cx| move_to(&dragged.node, None, None, cx))
}

fn drop_on(dragged: &TreeNode, target: &TreeNode, cx: &mut App) {
    let connections = State::global(cx).connections.read(cx);
    match *target {
        TreeNode::Folder(id) => move_to(dragged, Some(id), None, cx),
        TreeNode::Connection(id) => {
            let folder = connections.profile(id).and_then(|profile| profile.folder);
            let before = matches!(dragged, TreeNode::Connection(_)).then_some(id);
            move_to(dragged, folder, before, cx);
        }
        TreeNode::Object { .. } => {}
    }
}

fn move_to(dragged: &TreeNode, folder: Option<Uuid>, before: Option<Uuid>, cx: &mut App) {
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| match *dragged {
        TreeNode::Folder(id) => connections.move_folder(id, folder, before, cx),
        TreeNode::Connection(id) => connections.move_connection(id, folder, before, cx),
        TreeNode::Object { .. } => {}
    });
}
