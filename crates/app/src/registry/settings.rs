use gpui_kit::{
    App, SharedString,
    component::setting::{NumberFieldOptions, SettingField, SettingItem},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::state::settings;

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
    /// Built with [`switch`], [`choice`], or [`number`], or by hand.
    pub item: fn(&App) -> SettingItem,
}

impl SettingRow {
    pub const fn new(page: &'static str, item: fn(&App) -> SettingItem) -> Self {
        Self { page, item }
    }
}

#[allow(dead_code, reason = "no setting is a plain on or off yet")]
pub fn switch(
    setting: &'static Setting<bool>,
    title: &'static str,
    description: &'static str,
) -> SettingItem {
    let field = SettingField::switch(|cx| setting.get(cx), |value, cx| setting.set(value, cx));
    SettingItem::new(title, field.default_value(setting.default)).description(description)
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
    let field = field.default_value(f64::from(setting.default));
    SettingItem::new(title, field).description(description)
}
