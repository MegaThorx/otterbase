//! Shows the whole name of a row, only if the tree has no room for it.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{base::TestSupportExt as _, component::tooltip::Tooltip, prelude::*, *};

use super::{ObjectTree, rows::Row};

/// How a name was last drawn. Rows are drawn all the time, but only the one
/// under the mouse has to be measured.
#[derive(Clone, Default)]
pub struct Drawn(Rc<RefCell<Option<(Pixels, TextStyle)>>>);

impl Drawn {
    /// Goes into the element that cuts the name off, and takes no room there.
    pub fn watch(&self) -> impl IntoElement + use<> {
        let drawn = self.0.clone();
        canvas(
            move |bounds, window, _| {
                drawn.replace(Some((bounds.size.width, window.text_style())));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    }

    pub fn is_cut_off(&self, name: &SharedString, window: &Window) -> bool {
        let drawn = self.0.borrow();
        let Some((width, style)) = drawn.as_ref() else {
            return false;
        };
        // Names can hold line breaks, which are drawn as spaces.
        let name = SharedString::from(name.replace(['\n', '\r'], " "));
        let size = style.font_size.to_pixels(window.rem_size());
        let run = style.to_run(name.len());
        let line = window.text_system().shape_line(name, size, &[run], None);
        // Room is given out in whole pixels.
        line.width > *width + px(1.)
    }
}

#[derive(Clone)]
pub struct Hint {
    tree: WeakEntity<ObjectTree>,
    drawn: Drawn,
    name: SharedString,
    text: SharedString,
}

impl Hint {
    pub fn new(row: &Row, drawn: Drawn, tree: WeakEntity<ObjectTree>) -> Self {
        let name = row.label.clone();
        let text = match row.detail.is_empty() {
            true => name.clone(),
            false => format!("{name}\n{}", row.detail).into(),
        };
        Self {
            tree,
            drawn,
            name,
            text,
        }
    }

    pub fn build(&self, window: &mut Window, cx: &mut App) -> AnyView {
        let bubble = Tooltip::new(self.text.clone()).build(window, cx);
        let hint = self.clone();
        cx.new(|_| HintView { hint, bubble }).into()
    }

    /// The wait for it goes on while a menu opens, so it could cover that.
    pub fn is_shown(&self, window: &Window, cx: &App) -> bool {
        let tree = self.tree.upgrade();
        tree.is_some_and(|tree| !tree.read(cx).has_open_menu(window, cx))
            && self.drawn.is_cut_off(&self.name, window)
    }
}

/// Nothing, or the bubble.
struct HintView {
    hint: Hint,
    bubble: AnyView,
}

impl Render for HintView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_shown = self.hint.is_shown(window, cx);
        div().when(is_shown, |this| {
            this.child(
                div()
                    .id("whole-name")
                    .test_support()
                    .child(self.bubble.clone()),
            )
        })
    }
}
