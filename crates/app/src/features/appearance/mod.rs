//! Colors, fonts, and sizes. Light and dark follow the system unless the user
//! says otherwise.

use std::sync::OnceLock;

use gpui_kit::{
    App, SharedString, Window,
    component::{
        Theme, ThemeMode, ThemeRegistry,
        setting::{NumberFieldOptions, SettingField, SettingItem},
    },
    px,
};
use serde::{Deserialize, Serialize};

use crate::{
    registry::{Registry, Setting, SettingRow, choice, number},
    state::settings::SettingValues,
};

mod themes;

use themes::{DARK, LIGHT, Scheme};

const PAGE: &str = "Appearance";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Appearance {
    System,
    Light,
    Dark,
}

static APPEARANCE: Setting<Appearance> = Setting::new("appearance.theme", Appearance::System);
// Empty is what comes with the app.
static LIGHT_SCHEME: Setting<String> = Setting::new("appearance.light", String::new());
static DARK_SCHEME: Setting<String> = Setting::new("appearance.dark", String::new());
static EDITOR_FONT: Setting<String> = Setting::new("appearance.editor_font", String::new());
static EDITOR_SIZE: Setting<u32> = Setting::new("appearance.editor_size", 13);
static INTERFACE_SIZE: Setting<u32> = Setting::new("appearance.interface_size", 16);

const DEFAULT: &str = "Default";

pub fn register(registry: &mut Registry) {
    let rows: [fn(&App) -> SettingItem; 6] = [
        |_| {
            choice(
                &APPEARANCE,
                "Theme",
                "Light or dark.",
                &[
                    (Appearance::System, "Same as the system"),
                    (Appearance::Light, "Light"),
                    (Appearance::Dark, "Dark"),
                ],
            )
        },
        |_| {
            scheme_row(
                &LIGHT_SCHEME,
                LIGHT,
                "Light colors",
                "Used while it is light.",
            )
        },
        |_| scheme_row(&DARK_SCHEME, DARK, "Dark colors", "Used while it is dark."),
        |_| {
            size_row(
                &INTERFACE_SIZE,
                "Interface size",
                "The size of text outside the editor. Everything grows with it.",
                12.,
                24.,
            )
        },
        font_row,
        |_| {
            size_row(
                &EDITOR_SIZE,
                "Editor font size",
                "The size of SQL in the editor.",
                8.,
                32.,
            )
        },
    ];
    for row in rows {
        registry.setting(SettingRow::new(PAGE, row));
    }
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

fn size_row(
    setting: &'static Setting<u32>,
    title: &'static str,
    description: &'static str,
    min: f64,
    max: f64,
) -> SettingItem {
    let options = NumberFieldOptions { min, max, step: 1. };
    number(setting, title, description, options)
}

fn scheme_row(
    setting: &'static Setting<String>,
    schemes: &'static [Scheme],
    title: &'static str,
    description: &'static str,
) -> SettingItem {
    let names = schemes.iter().map(|scheme| (scheme.id, scheme.name));
    let options = [("", DEFAULT)].into_iter().chain(names);
    let options = options.map(|(id, name)| (id.into(), name.into()));
    text_row(setting, options.collect(), title, description)
}

fn font_row(cx: &App) -> SettingItem {
    let names = editor_fonts(cx).iter().cloned();
    let options = [("".into(), DEFAULT.into())].into_iter();
    let options = options.chain(names.map(|name| (name.clone(), name)));
    text_row(
        &EDITOR_FONT,
        options.collect(),
        "Editor font",
        "Fonts on this computer whose letters are all equally wide.",
    )
}

fn text_row(
    setting: &'static Setting<String>,
    options: Vec<(SharedString, SharedString)>,
    title: &'static str,
    description: &'static str,
) -> SettingItem {
    let field = SettingField::dropdown(
        options,
        |cx| setting.get(cx).into(),
        |value: SharedString, cx| setting.set(value.to_string(), cx),
    );
    SettingItem::new(title, field.default_value(SharedString::default())).description(description)
}

/// The fixed-width fonts, by name. Loading every font to measure it would take
/// too long, so the name decides.
fn editor_fonts(cx: &App) -> &'static [SharedString] {
    static FONTS: OnceLock<Vec<SharedString>> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut names = cx.text_system().all_font_names();
        names.retain(|name| is_fixed_width(name));
        names.sort_unstable_by_key(|name| name.to_lowercase());
        names.dedup();
        names.into_iter().map(SharedString::from).collect()
    })
}

fn is_fixed_width(name: &str) -> bool {
    const WORDS: [&str; 14] = [
        "mono",
        "code",
        "courier",
        "consolas",
        "menlo",
        "monaco",
        "hack",
        "iosevka",
        "terminal",
        "typewriter",
        "fixed",
        "inconsolata",
        "cascadia",
        "console",
    ];
    let lower = name.to_lowercase();
    let mut words = lower.split(|c: char| !c.is_alphanumeric());
    // "Monotype Corsiva" and "Barcode" are neither.
    !name.starts_with('.')
        && words.any(|word| {
            WORDS.contains(&word)
                || word.ends_with("mono")
                || (word.ends_with("code") && !word.ends_with("barcode"))
        })
}

fn apply(window: &mut Window, cx: &mut App) {
    let dark = match APPEARANCE.get(cx) {
        Appearance::System => ThemeMode::from(window.appearance()).is_dark(),
        Appearance::Light => false,
        Appearance::Dark => true,
    };
    let (setting, schemes) = match dark {
        true => (&DARK_SCHEME, DARK),
        false => (&LIGHT_SCHEME, LIGHT),
    };
    let id = setting.get(cx);
    let scheme = schemes.iter().find(|scheme| scheme.id == id);
    let config = scheme.map(Scheme::config).unwrap_or_else(|| {
        let known = ThemeRegistry::global(cx);
        match dark {
            true => known.default_dark_theme().clone(),
            false => known.default_light_theme().clone(),
        }
    });
    // A font that isn't there any more would end the app.
    let chosen = EDITOR_FONT.get(cx);
    let font = editor_fonts(cx).iter().find(|name| ***name == *chosen);
    let font = font.unwrap_or_else(|| default_font(cx)).clone();
    let (editor, interface) = (EDITOR_SIZE.get(cx), INTERFACE_SIZE.get(cx));
    Theme::update(cx, |theme| theme.apply_config(&config));
    // Colors set together with the theme would be lost.
    Theme::update(cx, |theme| {
        // The dark theme's own color can hardly be read.
        theme.table_head_foreground = theme.muted_foreground;
        theme.mono_font_family = font;
        theme.mono_font_size = px(editor.clamp(8, 32) as f32);
        theme.font_size = px(interface.clamp(12, 24) as f32);
    });
}

/// What the theme had found before the first change.
fn default_font(cx: &App) -> &'static SharedString {
    static FONT: OnceLock<SharedString> = OnceLock::new();
    FONT.get_or_init(|| Theme::global(cx).mono_font_family.clone())
}

#[cfg(test)]
mod tests {
    use super::is_fixed_width;

    #[test]
    fn fonts_for_the_editor_are_known_by_name() {
        for name in [
            "JetBrains Mono",
            "Fira Code",
            "JetBrainsMono Nerd Font",
            "Courier New",
            "Source Code Pro",
            "Hack",
            "Noto Sans Mono CJK JP",
        ] {
            assert!(is_fixed_width(name), "{name}");
        }
        for name in [
            "Monotype Corsiva",
            "Noto Sans",
            "Libre Barcode",
            ".SystemUIFont",
        ] {
            assert!(!is_fixed_width(name), "{name}");
        }
    }
}
