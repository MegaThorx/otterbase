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
    ui::{self, Look},
};

mod themes;

use themes::{DARK, LIGHT, OTTER_RIVER, Scheme, otter_river};

const PAGE: &str = "Appearance";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Appearance {
    System,
    Light,
    Dark,
}

static APPEARANCE: Setting<Appearance> = Setting::new("appearance.theme", Appearance::System);
// Empty is what comes with the app: Otter river, and the light colors of the
// toolkit. The id of a scheme is never shown, so the old dark default has one.
static LIGHT_SCHEME: Setting<String> = Setting::new("appearance.light", String::new());
static DARK_SCHEME: Setting<String> = Setting::new("appearance.dark", String::new());
static EDITOR_FONT: Setting<String> = Setting::new("appearance.editor_font", String::new());
static EDITOR_SIZE: Setting<u32> = Setting::new("appearance.editor_size", 13);
static INTERFACE_SIZE: Setting<u32> = Setting::new("appearance.interface_size", ui::BASE as u32);

const DEFAULT: &str = "Default";
/// The dark colors of the toolkit, which were the default before.
const PLAIN: (&str, &str) = ("plain", "Plain");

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
                [("", DEFAULT)],
                LIGHT,
                "Light colors",
                "Used while it is light.",
            )
        },
        |_| {
            scheme_row(
                &DARK_SCHEME,
                [PLAIN],
                DARK,
                "Dark colors",
                "Used while it is dark.",
            )
        },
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
    of_toolkit: [(&'static str, &'static str); 1],
    schemes: &'static [Scheme],
    title: &'static str,
    description: &'static str,
) -> SettingItem {
    let names = schemes.iter().map(|scheme| (scheme.id, scheme.name));
    let mut options: Vec<_> = of_toolkit.into_iter().chain(names).collect();
    // The default comes first.
    options.sort_by_key(|(id, _)| !id.is_empty());
    let options = options
        .into_iter()
        .map(|(id, name)| (id.into(), name.into()));
    text_row(setting, options.collect(), title, description)
}

fn font_row(cx: &App) -> SettingItem {
    let names = editor_fonts(cx).iter().cloned();
    let options = [("".into(), ui::CODE_FONT.into())].into_iter();
    let names = names.filter(|name| name != ui::CODE_FONT);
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

pub fn apply(window: &mut Window, cx: &mut App) {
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
    // One that is gone is the same as none.
    let scheme = scheme.or((dark && id != PLAIN.0).then_some(&OTTER_RIVER));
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
        theme.radius = px(10.);
        theme.radius_lg = px(14.);
    });
    let look = match scheme.is_some_and(|scheme| scheme.id.is_empty() && dark) {
        true => otter_river(),
        false => Look::of(Theme::global(cx)),
    };
    cx.set_global(look);
}

/// Loads the letters, and gives every role a color before anything is drawn.
/// The settings follow later.
pub fn init(cx: &mut App) {
    match ui::load_fonts(cx) {
        Ok(()) => Theme::update(cx, |theme| {
            theme.font_family = ui::TEXT_FONT.into();
            theme.mono_font_family = ui::CODE_FONT.into();
        }),
        // The fonts of the system do as well.
        Err(error) => eprintln!("The fonts of Otterbase can't be used: {error:#}"),
    }
    default_font(cx);
    cx.set_global(Look::of(Theme::global(cx)));
}

/// Our own, or what the toolkit found if that can't be used.
fn default_font(cx: &App) -> &'static SharedString {
    static FONT: OnceLock<SharedString> = OnceLock::new();
    FONT.get_or_init(|| Theme::global(cx).mono_font_family.clone())
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use otterbase_store::Store;

    use super::{
        APPEARANCE, Appearance, DARK, DARK_SCHEME, LIGHT, LIGHT_SCHEME, OTTER_RIVER, PLAIN, apply,
        is_fixed_width,
    };
    use crate::{
        tests::TestApp,
        ui::{ActiveLook as _, contrast},
    };

    #[gpui_kit::test]
    fn a_saved_scheme_survives(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        app.update(|_, cx| APPEARANCE.set(Appearance::Dark, cx));
        app.update(apply);
        let usual = app.update(|_, cx| cx.look().sheet);
        assert_eq!(usual, super::otter_river().sheet);
        let other = DARK.iter().find(|scheme| scheme.id != OTTER_RIVER.id);
        let other = other.unwrap().id;
        app.update(|_, cx| DARK_SCHEME.set(other.to_owned(), cx));
        app.update(apply);
        let chosen = app.update(|_, cx| cx.look().sheet);
        assert_ne!(chosen, usual);

        let store = app.quit();
        let mut app = TestApp::start(store, &mut cx.new_app());
        app.update(|_, cx| {
            assert_eq!(DARK_SCHEME.get(cx), other);
            assert_eq!(cx.look().sheet, chosen);
        });
    }

    #[gpui_kit::test]
    fn every_role_can_be_read_in_every_scheme(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let light = LIGHT.iter().map(|scheme| (Appearance::Light, scheme.id));
        let dark = DARK.iter().map(|scheme| (Appearance::Dark, scheme.id));
        let others = [(Appearance::Light, ""), (Appearance::Dark, PLAIN.0)];
        let mut poor = Vec::new();
        for (appearance, id) in light.chain(dark).chain(others) {
            app.update(|_, cx| {
                APPEARANCE.set(appearance, cx);
                LIGHT_SCHEME.set(id.to_owned(), cx);
                DARK_SCHEME.set(id.to_owned(), cx);
            });
            app.update(apply);
            let look = app.update(|_, cx| *cx.look());
            let mut check = |what: &str, text, on| {
                let contrast = contrast(text, on);
                if contrast < 4.5 {
                    poor.push(format!("{id} {what}: {contrast:.2}"));
                }
            };
            for (name, on) in [
                ("field", look.field),
                ("window", look.window),
                ("sheet", look.sheet),
                ("raised", look.raised),
                ("chosen", look.chosen),
            ] {
                check(&format!("text on {name}"), look.text, on);
                if name != "chosen" {
                    check(&format!("quiet on {name}"), look.quiet, on);
                }
            }
            for (name, on) in [
                ("changed", look.changed),
                ("added", look.added),
                ("removed", look.removed),
                ("water", look.water.1),
                ("staging water", look.staging_water.1),
                ("production water", look.production_water.1),
            ] {
                check(&format!("text on {name}"), look.text, on);
            }
            for (name, color) in [
                ("accent", look.accent),
                ("rows", look.rows),
                ("code", look.code),
                ("key", look.key),
                ("danger", look.danger),
                ("warning", look.warning),
                ("success", look.success),
                ("info", look.info),
            ] {
                check(&format!("{name} on sheet"), color, look.sheet);
                check(&format!("{name} on window"), color, look.window);
            }
            for (name, (back, text)) in [
                ("accent", (look.accent, look.on_accent)),
                ("danger", (look.danger, look.on_danger)),
                ("warning", (look.warning, look.on_warning)),
                ("development", look.development),
                ("key tag", look.key_tag),
                ("row tag", look.row_tag),
            ] {
                check(&format!("on {name}"), text, back);
            }
        }
        assert!(poor.is_empty(), "{poor:#?}");
    }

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
