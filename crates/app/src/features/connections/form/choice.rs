use gpui_kit::{
    component::{
        IndexPath,
        select::{Select, SelectItem, SelectState},
    },
    prelude::*,
    *,
};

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

    pub fn field(&self, label: &'static str) -> Select<Vec<Item<T>>> {
        Select::new(&self.0).accessibility_label(label)
    }
}
