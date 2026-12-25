use std::ops::RangeInclusive;

use gpui_kit::{
    App, AppContext as _, Focusable as _, InteractiveElement as _, ParentElement as _,
    SharedString, Styled as _,
    assets::IconName,
    component::{
        Disableable as _, h_flex,
        input::{Input, InputEvent, InputState},
        setting::{NumberFieldOptions, SettingField, SettingItem},
    },
    div,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    state::settings,
    ui::{self, Letters as _},
};

/// A value the user can change. Declare it as a `static` next to the code
/// that uses it.
pub struct Setting<T: 'static> {
    /// Never changes, because saved settings refer to it. `feature.name`.
    pub key: &'static str,
    pub default: T,
}

pub trait SettingValue: Serialize + DeserializeOwned + Clone + PartialEq + 'static {}

impl<T: Serialize + DeserializeOwned + Clone + PartialEq + 'static> SettingValue for T {}

impl<T: SettingValue> Setting<T> {
    pub const fn new(key: &'static str, default: T) -> Self {
        Self { key, default }
    }

    pub fn get(&self, cx: &App) -> T {
        settings::get(self.key, cx).unwrap_or_else(|| self.default.clone())
    }

    pub fn set(&self, value: T, cx: &mut App) {
        let changed = value != self.default;
        settings::set(self.key, changed.then_some(value), cx);
    }
}

/// How a setting looks in the settings.
#[derive(Clone, Copy)]
pub struct SettingRow {
    /// `General` comes first, the others follow by name.
    pub page: &'static str,
    /// Built with [`switch`], [`choice`], [`number`], or [`text`], or by hand.
    pub item: fn(&App) -> SettingItem,
    /// Stands above it, if it isn't one line among others.
    pub heading: Option<&'static str>,
}

impl SettingRow {
    pub const fn new(page: &'static str, item: fn(&App) -> SettingItem) -> Self {
        Self {
            page,
            item,
            heading: None,
        }
    }

    /// Set apart from the others, with this above it. For what needs more room
    /// than a line.
    pub const fn heading(mut self, heading: &'static str) -> Self {
        self.heading = Some(heading);
        self
    }
}

pub fn switch(
    setting: &'static Setting<bool>,
    title: &'static str,
    description: &'static str,
) -> SettingItem {
    let field = SettingField::switch(|cx| setting.get(cx), |value, cx| setting.set(value, cx));
    SettingItem::new(title, field.default_value(setting.default)).description(description)
}

/// One of two or three values with short names, all of them in sight.
pub fn segments<T: SettingValue>(
    setting: &'static Setting<T>,
    title: &'static str,
    description: &'static str,
    options: &'static [(T, &'static str)],
) -> SettingItem {
    let field = SettingField::render(move |_, _, cx| {
        let now = setting.get(cx);
        let chosen = options.iter().position(|(value, _)| *value == now);
        let titles = options.iter().map(|(_, title)| *title);
        ui::segments(setting.key, titles, chosen, |ix, _, cx| {
            setting.set(options[ix].0.clone(), cx);
        })
    });
    let field = field.on_reset(
        |cx| setting.get(cx) != setting.default,
        |_, cx| setting.set(setting.default.clone(), cx),
    );
    SettingItem::new(title, field).description(description)
}

/// A size in pixels, changed by one at a time.
pub fn pixels(
    setting: &'static Setting<u32>,
    title: &'static str,
    description: &'static str,
    range: RangeInclusive<u32>,
) -> SettingItem {
    let field = SettingField::render(move |_, _, cx| {
        let (min, max) = (*range.start(), *range.end());
        let now = setting.get(cx).clamp(min, max);
        let step = |id: &'static str, icon, name: &str, to: u32, cx: &App| {
            ui::icon_button(id, icon, format!("{title}: {name}"), cx)
                .disabled(!(min..=max).contains(&to))
                .on_click(move |_, _, cx| setting.set(to, cx))
        };
        h_flex()
            .id(setting.key)
            .gap(ui::size(4.))
            .child(step("smaller", IconName::Minus, "smaller", now - 1, cx))
            .child(
                div()
                    .w(ui::size(48.))
                    .text_center()
                    .title_font()
                    .body()
                    .child(format!("{now} px")),
            )
            .child(step("larger", IconName::Plus, "larger", now + 1, cx))
    });
    let field = field.on_reset(
        |cx| setting.get(cx) != setting.default,
        |_, cx| setting.set(setting.default, cx),
    );
    SettingItem::new(title, field).description(description)
}

/// One of a few values, each with its label.
pub fn choice<T: SettingValue>(
    setting: &'static Setting<T>,
    title: &'static str,
    description: &'static str,
    options: &'static [(T, &'static str)],
) -> SettingItem {
    let label = |value: &T| {
        let option = options.iter().find(|(option, _)| option == value);
        SharedString::from(option.map_or("", |(_, label)| label))
    };
    let labels = options
        .iter()
        .map(|(_, label)| ((*label).into(), (*label).into()));
    let field = SettingField::dropdown(
        labels.collect(),
        move |cx| label(&setting.get(cx)),
        |label, cx| {
            if let Some((value, _)) = options.iter().find(|(_, other)| label == *other) {
                setting.set(value.clone(), cx);
            }
        },
    );
    SettingItem::new(title, field.default_value(label(&setting.default))).description(description)
}

/// A line of text. The space around it doesn't count.
pub fn text(
    setting: &'static Setting<String>,
    title: &'static str,
    description: &'static str,
) -> SettingItem {
    let field = SettingField::render(move |_, window, cx| {
        let state = window.use_keyed_state(setting.key, cx, |window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(setting.get(cx)));
            let changes = cx.subscribe(&input, move |_, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().trim().to_owned();
                    setting.set(text, cx);
                }
            });
            (input, changes)
        });
        let input = state.read(cx).0.clone();
        // What is being typed always counts more than what is saved.
        let is_typing = input.focus_handle(cx).is_focused(window);
        let saved = setting.get(cx);
        if !is_typing && input.read(cx).value().trim() != saved {
            input.update(cx, |input, cx| input.set_value(saved, window, cx));
        }
        Input::new(&input).aria_label(title).w_64()
    });
    SettingItem::new(title, field).description(description)
}

pub fn number(
    setting: &'static Setting<u32>,
    title: &'static str,
    description: &'static str,
    options: NumberFieldOptions,
) -> SettingItem {
    let (min, max) = (options.min, options.max);
    let field = SettingField::number_input(
        options,
        |cx| f64::from(setting.get(cx)),
        // A float becomes the nearest number that fits, even if it is NaN.
        move |value, cx| setting.set(value.clamp(min, max) as u32, cx),
    );
    // Five figures don't fit into what the toolkit gives them.
    let field = field.default_value(f64::from(setting.default)).w_40();
    SettingItem::new(title, field).description(description)
}
