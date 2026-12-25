use gpui_kit::{
    component::{
        IndexPath,
        select::{Select, SelectItem, SelectState},
    },
    prelude::*,
    *,
};

use super::{ActiveLook as _, size};

/// One of a few values, picked from a list.
pub struct Choice<T: Clone + PartialEq + 'static>(Entity<SelectState<Vec<Item<T>>>>);

#[derive(Clone)]
pub struct Item<T> {
    value: T,
    title: SharedString,
}

impl<T: Clone + PartialEq> SelectItem for Item<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &T {
        &self.value
    }
}

impl<T: Clone + PartialEq + 'static> Choice<T> {
    pub fn new(
        options: impl IntoIterator<Item = (T, SharedString)>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let items: Vec<_> = options
            .into_iter()
            .map(|(value, title)| Item { value, title })
            .collect();
        let first = Some(IndexPath::new(0));
        Self(cx.new(|cx| SelectState::new(items, first, window, cx)))
    }

    pub fn state(&self) -> &Entity<SelectState<Vec<Item<T>>>> {
        &self.0
    }

    pub fn value(&self, cx: &App) -> Option<T> {
        self.0.read(cx).selected_value().cloned()
    }

    pub fn select(&self, value: T, window: &mut Window, cx: &mut App) {
        self.0.update(cx, |state, cx| {
            state.set_selected_value(&value, window, cx);
        });
    }

    /// Offers other values. The selected one stays, if it is among them.
    pub fn set_options(
        &self,
        options: impl IntoIterator<Item = (T, SharedString)>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let items = options.into_iter();
        let items: Vec<_> = items.map(|(value, title)| Item { value, title }).collect();
        let selected = self.value(cx);
        self.0.update(cx, |state, cx| {
            let at = items
                .iter()
                .position(|item| Some(&item.value) == selected.as_ref());
            let at = at.or((!items.is_empty()).then_some(0)).map(IndexPath::new);
            state.set_items(items, window, cx);
            state.set_selected_index(at, window, cx);
        });
    }

    pub fn field(&self, label: &'static str) -> ChoiceField<T> {
        ChoiceField(Select::new(&self.0).accessibility_label(label))
    }
}

/// The toolkit's field, which doesn't show that the mouse is over it.
#[derive(IntoElement)]
pub struct ChoiceField<T: Clone + PartialEq + 'static>(Select<Vec<Item<T>>>);

impl<T: Clone + PartialEq + 'static> Styled for ChoiceField<T> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.0.style()
    }
}

impl<T: Clone + PartialEq + 'static> RenderOnce for ChoiceField<T> {
    fn render(mut self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        const GROUP: &str = "choice";
        let line = cx.look().accent;
        let mut edge = div().w_full();
        edge.style().refine(self.0.style());
        div()
            .group(GROUP)
            .relative()
            .size_full()
            .child(self.0)
            .child(
                edge.absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .rounded(size(10.))
                    .border_1()
                    .border_color(transparent_black())
                    .group_hover(GROUP, |this| this.border_color(line.opacity(0.6))),
            )
    }
}
