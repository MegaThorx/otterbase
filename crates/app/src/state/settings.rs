//! The values of all settings. Read and write them through
//! [`Setting`](crate::registry::Setting), and use `cx.observe_global` with
//! [`SettingValues`] to hear about changes.

use std::collections::BTreeMap;

use gpui_kit::{App, BorrowAppContext as _, Global};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::{State, notices};

#[derive(Default)]
pub struct SettingValues(pub BTreeMap<String, Value>);

impl Global for SettingValues {}

/// `None` if the user never changed it, or if it can't be understood.
pub fn get<T: DeserializeOwned>(key: &str, cx: &App) -> Option<T> {
    let value = cx.global::<SettingValues>().0.get(key)?;
    serde_json::from_value(value.clone()).ok()
}

/// `None` goes back to the default.
pub fn set<T: Serialize>(key: &str, value: Option<T>, cx: &mut App) {
    let value = value.and_then(|value| serde_json::to_value(value).ok());
    let settings = State::global(cx).store.settings();
    let reply = match &value {
        Some(value) => settings.set(key, value),
        None => settings.reset(key),
    };
    notices::report(reply, cx);
    cx.update_global::<SettingValues, _>(|values, _| match value {
        Some(value) => values.0.insert(key.to_owned(), value),
        None => values.0.remove(key),
    });
}
