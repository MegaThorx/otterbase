//! Light and dark, following the system unless the user says otherwise.

use gpui_kit::{
    App, Window,
    component::{Theme, ThemeMode},
};
use serde::{Deserialize, Serialize};

use crate::{
    registry::{Registry, Setting, SettingRow, choice},
    state::settings::SettingValues,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Appearance {
    System,
    Light,
    Dark,
}

static APPEARANCE: Setting<Appearance> = Setting::new("appearance.theme", Appearance::System);

pub fn register(registry: &mut Registry) {
    registry.setting(SettingRow::new("General", |_| {
        choice(
            &APPEARANCE,
            "Theme",
            "The colors of the whole window.",
            &[
                (Appearance::System, "Same as the system"),
                (Appearance::Light, "Light"),
                (Appearance::Dark, "Dark"),
            ],
        )
    }));
    registry.on_start(|window, cx| {
        apply(window, cx);
        window.observe_window_appearance(apply).detach();
        let window = window.window_handle();
        cx.observe_global::<SettingValues>(move |cx| {
            // The setting may be changed from inside an event of the window.
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| apply(window, cx));
            });
        })
        .detach();
    });
}

fn apply(window: &mut Window, cx: &mut App) {
    match APPEARANCE.get(cx) {
        Appearance::System => Theme::sync_system_appearance(Some(window), cx),
        Appearance::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        Appearance::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
    }
    // The dark theme's own color can hardly be read.
    let theme = Theme::global_mut(cx);
    theme.table_head_foreground = theme.muted_foreground;
}
