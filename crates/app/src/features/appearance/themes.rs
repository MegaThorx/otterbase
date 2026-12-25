//! The color schemes that come with Otterbase. Each is a handful of colors
//! from which all others follow.
//!
//! Solarized (Ethan Schoonover), Nord (Sven Greb), Gruvbox (Pavel Pertsev),
//! and Catppuccin are under the MIT licence. Some shades are stronger here
//! than in the originals, so that small text can be read well.

use std::rc::Rc;

use gpui_kit::{
    Hsla,
    component::{Colorize as _, ThemeConfig, ThemeMode},
    rgb,
};
use serde_json::{Map, Value, json};

use crate::ui::Look;

pub struct Scheme {
    /// Never changes, because saved settings refer to it.
    pub id: &'static str,
    pub name: &'static str,
    dark: bool,
    background: &'static str,
    /// Bars, panels, and the heads of tables.
    bar: &'static str,
    /// Under the mouse, and buttons.
    raised: &'static str,
    border: &'static str,
    text: &'static str,
    muted: &'static str,
    accent: &'static str,
    /// Text on the accent and on the other strong colors.
    on_accent: &'static str,
    red: &'static str,
    orange: &'static str,
    yellow: &'static str,
    green: &'static str,
    cyan: &'static str,
    blue: &'static str,
    purple: &'static str,
    /// Keywords, texts, numbers, functions, comments, and tables in SQL. Without
    /// it, they take the colors from above.
    sql: Option<[&'static str; 6]>,
    /// Parts of the theme that differ from what follows from the colors.
    own: &'static [(&'static str, &'static [&'static str])],
}

impl Scheme {
    fn sql_colors(&self) -> [&'static str; 6] {
        self.sql.unwrap_or([
            self.purple,
            self.green,
            self.orange,
            self.blue,
            self.muted,
            self.cyan,
        ])
    }

    /// What a picture of it shows: around, page, and the two colors that stand
    /// out most.
    pub fn colors(&self) -> [Hsla; 4] {
        let color = |hex: &str| Hsla::parse_hex(hex).unwrap_or_default();
        [self.bar, self.background, self.accent, self.orange].map(color)
    }
}

/// The dark colors that come with the app, taken from its icon. See
/// `docs/DESIGN.md`.
pub const OTTER_RIVER: Scheme = Scheme {
    id: "",
    name: "Otter river",
    dark: true,
    background: "#173842",
    bar: "#102b34",
    raised: "#214852",
    border: "#2d5a65",
    text: "#f6ecdd",
    muted: "#a9c0c1",
    accent: "#58d0c8",
    on_accent: "#04252a",
    red: "#ff9078",
    orange: "#eebc91",
    yellow: "#f0bd57",
    green: "#8fd19a",
    cyan: "#74dbd3",
    blue: "#9ccbf5",
    purple: "#d5b8f2",
    sql: Some([
        "#74dbd3", "#eebc91", "#f3d083", "#9ccbf5", "#8fb0b0", "#d5b8f2",
    ]),
    own: &[
        (CHOSEN, &["button.active.background"]),
        // Menus and buttons are as raised as what is under the mouse elsewhere,
        // so there it has to be brighter still.
        (HOVERED, &["accent.background", "button.hover.background"]),
        (
            CHOSEN,
            &["list.active.background", "table.active.background"],
        ),
        (
            CHOSEN,
            &["secondary.active.background", "secondary.hover.background"],
        ),
        ("#214852", &["button.background", "popover.background"]),
        (
            "#3a0d04",
            &["danger.foreground", "button.danger.foreground"],
        ),
        (
            "#ff9078",
            &[
                "button.danger.background",
                "button.danger.active.background",
            ],
        ),
        ("#ffa591", &["button.danger.hover.background"]),
        ("#332200", &["warning.foreground"]),
        (ROW_LINE, &["table.row.border"]),
        (
            "#1c404a",
            &["table.hover.background", "list.hover.background"],
        ),
        ("#5b8791", &["switch.background"]),
        ("#05141a8c", &["overlay"]),
    ],
};

const CHOSEN: &str = "#1f5a62";
const HOVERED: &str = "#2c6873";
const ROW_LINE: &str = "#1f4650";

/// The roles in [`OTTER_RIVER`] that a theme of the toolkit doesn't have.
pub fn otter_river() -> Look {
    let color = |hex: u32| Hsla::from(rgb(hex));
    let pair = |one, other| (color(one), color(other));
    Look {
        field: color(0x0c222a),
        window: color(0x102b34),
        sheet: color(0x173842),
        raised: color(0x214852),
        chosen: color(0x1f5a62),
        line: color(0x2d5a65),
        row_line: color(0x1f4650),
        text: color(0xf6ecdd),
        quiet: color(0xa9c0c1),
        accent: color(0x58d0c8),
        on_accent: color(0x04252a),
        rows: color(0x58d0c8),
        code: color(0x9ccbf5),
        key: color(0xd9a077),
        shortcut: color(0xf4dfc4),
        danger: color(0xff9078),
        on_danger: color(0x3a0d04),
        warning: color(0xf0bd57),
        on_warning: color(0x332200),
        success: color(0x8fd19a),
        info: color(0x9ccbf5),
        changed: color(0x5a4425),
        added: color(0x1f5647),
        removed: color(0x6b352c),
        development: pair(0x1d5a4a, 0xc6f0d4),
        key_tag: pair(0x5a3a26, 0xf4dfc4),
        row_tag: pair(0x185a60, 0xc9f6f2),
        water: pair(0x176570, 0x0d4a55),
        staging_water: pair(0x7d5a14, 0x60430b),
        production_water: pair(0x8e3423, 0x6f2517),
    }
}

/// The same river by day, the light colors that come with the app.
pub const OTTER_SHORE: Scheme = Scheme {
    id: "",
    name: "Otter shore",
    dark: false,
    background: "#fafdfd",
    bar: "#e4eff0",
    raised: "#d6e6e8",
    border: "#b5cfd2",
    text: "#12313a",
    muted: "#45626a",
    accent: "#0e6d77",
    on_accent: "#ffffff",
    red: "#b93a24",
    orange: "#8f4f20",
    yellow: "#7d5700",
    green: "#25693c",
    cyan: "#0e6d77",
    blue: "#1b5f9c",
    purple: "#694a9c",
    sql: Some([
        "#0e6d77", "#8f4f20", "#7d5700", "#1b5f9c", "#587178", "#694a9c",
    ]),
    own: &[
        (
            "#ffffff",
            &["danger.foreground", "button.danger.foreground"],
        ),
        (
            "#b93a24",
            &[
                "button.danger.background",
                "button.danger.active.background",
            ],
        ),
        ("#a53320", &["button.danger.hover.background"]),
    ],
};

pub const LIGHT: &[Scheme] = &[
    OTTER_SHORE,
    Scheme {
        id: "solarized",
        name: "Solarized",
        dark: false,
        background: "#fdf6e3",
        bar: "#eee8d5",
        raised: "#e6dfc8",
        border: "#d9d2bc",
        text: "#3f535a",
        muted: "#5b6b71",
        accent: "#1a6fa8",
        on_accent: "#ffffff",
        red: "#c22b28",
        orange: "#b0410f",
        yellow: "#846300",
        green: "#5c6b00",
        cyan: "#17736c",
        blue: "#1a6fa8",
        purple: "#5a5fb5",
        sql: None,
        own: &[],
    },
    Scheme {
        id: "gruvbox",
        name: "Gruvbox",
        dark: false,
        background: "#fbf1c7",
        bar: "#f2e5bc",
        raised: "#ebdbb2",
        border: "#d5c4a1",
        text: "#3c3836",
        muted: "#665c54",
        accent: "#076678",
        on_accent: "#ffffff",
        red: "#9d0006",
        orange: "#a53503",
        yellow: "#855a0c",
        green: "#666000",
        cyan: "#38694b",
        blue: "#076678",
        purple: "#8f3f71",
        sql: None,
        own: &[],
    },
    Scheme {
        id: "catppuccin",
        name: "Catppuccin Latte",
        dark: false,
        background: "#eff1f5",
        bar: "#e6e9ef",
        raised: "#dce0e8",
        border: "#ccd0da",
        text: "#4c4f69",
        muted: "#5f6279",
        accent: "#7c2fe0",
        on_accent: "#ffffff",
        red: "#c50d36",
        orange: "#b04400",
        yellow: "#8c5a0c",
        green: "#2c7a1e",
        cyan: "#12737a",
        blue: "#1a5de0",
        purple: "#7c2fe0",
        sql: None,
        own: &[],
    },
];

pub const DARK: &[Scheme] = &[
    OTTER_RIVER,
    Scheme {
        id: "solarized",
        name: "Solarized",
        dark: true,
        background: "#002b36",
        bar: "#073642",
        raised: "#0f4250",
        border: "#1a4b58",
        text: "#c3cfcf",
        muted: "#93a1a1",
        accent: "#4aa3df",
        on_accent: "#00212b",
        red: "#f0706d",
        orange: "#e8814f",
        yellow: "#d0a215",
        green: "#a3b51a",
        cyan: "#3dbdb3",
        blue: "#4aa3df",
        purple: "#a2a6e6",
        sql: None,
        own: &[],
    },
    Scheme {
        id: "nord",
        name: "Nord",
        dark: true,
        background: "#2e3440",
        bar: "#353c4a",
        raised: "#434c5e",
        border: "#4c566a",
        text: "#e5e9f0",
        muted: "#b0b9c9",
        accent: "#88c0d0",
        on_accent: "#2e3440",
        red: "#e08a93",
        orange: "#dd9a83",
        yellow: "#ebcb8b",
        green: "#a3be8c",
        cyan: "#8fbcbb",
        blue: "#8fb3d9",
        purple: "#c7a0c0",
        sql: None,
        own: &[],
    },
    Scheme {
        id: "gruvbox",
        name: "Gruvbox",
        dark: true,
        background: "#282828",
        bar: "#32302f",
        raised: "#3c3836",
        border: "#504945",
        text: "#ebdbb2",
        muted: "#bdae93",
        accent: "#83a598",
        on_accent: "#1d2021",
        red: "#fb6a58",
        orange: "#fe8019",
        yellow: "#fabd2f",
        green: "#b8bb26",
        cyan: "#8ec07c",
        blue: "#83a598",
        purple: "#d3869b",
        sql: None,
        own: &[],
    },
    Scheme {
        id: "catppuccin",
        name: "Catppuccin Mocha",
        dark: true,
        background: "#1e1e2e",
        bar: "#181825",
        raised: "#313244",
        border: "#45475a",
        text: "#cdd6f4",
        muted: "#a6adc8",
        accent: "#cba6f7",
        on_accent: "#1e1e2e",
        red: "#f38ba8",
        orange: "#fab387",
        yellow: "#f9e2af",
        green: "#a6e3a1",
        cyan: "#94e2d5",
        blue: "#89b4fa",
        purple: "#cba6f7",
        sql: None,
        own: &[],
    },
];

impl Scheme {
    /// The line of the caret lies in the sheet, so it must not look like a
    /// field.
    fn active_line(&self) -> &'static str {
        match (self.id, self.dark) {
            ("", true) => "#1b414c",
            _ => self.bar,
        }
    }

    pub fn config(&self) -> Rc<ThemeConfig> {
        let faint = |color: &str| format!("{color}33");
        let selection = format!("{}4d", self.accent);
        let strong = |color: &str| format!("{color}e6");
        let style = |color: &str| json!({ "color": color });
        let mode = match self.dark {
            true => "dark",
            false => "light",
        };
        let colors: [(&str, &[&str]); 21] = [
            (
                self.raised,
                &[
                    "accent.background",
                    "list.hover.background",
                    "muted.background",
                    "secondary.background",
                    "sidebar.accent.background",
                    "skeleton.background",
                    "table.hover.background",
                ],
            ),
            (
                self.text,
                &[
                    "accent.foreground",
                    "foreground",
                    "group_box.foreground",
                    "caret",
                    "description_list.label.foreground",
                    "popover.foreground",
                    "secondary.foreground",
                    "sidebar.foreground",
                    "sidebar.accent.foreground",
                    "tab.active.foreground",
                ],
            ),
            (
                self.background,
                &[
                    "accordion.background",
                    "background",
                    "list.background",
                    "list.even.background",
                    "popover.background",
                    "slider.thumb.background",
                    "tab.active.background",
                    "table.background",
                    "table.even.background",
                ],
            ),
            (
                self.border,
                &[
                    "border",
                    "input.border",
                    "chart.grid",
                    "secondary.hover.background",
                    "secondary.active.background",
                    "sidebar.border",
                    "switch.background",
                    "table.row.border",
                    "title_bar.border",
                    "status_bar.border",
                    "window.border",
                ],
            ),
            (
                self.bar,
                &[
                    "group_box.background",
                    "description_list.label.background",
                    "list.head.background",
                    "sidebar.background",
                    "tab_bar.background",
                    "tab_bar.segmented.background",
                    "table.head.background",
                    "title_bar.background",
                    "status_bar.background",
                ],
            ),
            (
                self.accent,
                &[
                    "ring",
                    "drag.border",
                    "link",
                    "link.active",
                    "list.active.border",
                    "list.highlight.foreground",
                    "primary.background",
                    "progress.bar.background",
                    "sidebar.primary.background",
                    "slider.background",
                    "table.active.border",
                ],
            ),
            (self.blue, &["chart.1", "base.blue"]),
            (
                self.green,
                &[
                    "chart.2",
                    "chart.bullish",
                    "success.background",
                    "base.green",
                ],
            ),
            (self.orange, &["chart.3"]),
            (self.purple, &["chart.4", "base.magenta"]),
            (self.cyan, &["chart.5", "info.background", "base.cyan"]),
            (
                self.red,
                &["chart.bearish", "danger.background", "base.red"],
            ),
            (
                self.on_accent,
                &[
                    "danger.foreground",
                    "info.foreground",
                    "success.foreground",
                    "warning.foreground",
                    "primary.foreground",
                    "sidebar.primary.foreground",
                ],
            ),
            (
                &strong(self.red),
                &["danger.hover.background", "danger.active.background"],
            ),
            (self.yellow, &["warning.background", "base.yellow"]),
            (
                &faint(self.accent),
                &[
                    "drop_target.background",
                    "list.active.background",
                    "table.active.background",
                ],
            ),
            (
                &strong(self.accent),
                &[
                    "link.hover",
                    "primary.hover.background",
                    "primary.active.background",
                ],
            ),
            (
                self.muted,
                &[
                    "muted.foreground",
                    "scrollbar.thumb.hover.background",
                    "tab.foreground",
                    "table.head.foreground",
                ],
            ),
            ("#00000000", &["scrollbar.background", "tab.background"]),
            (
                &format!("{}80", self.muted),
                &["scrollbar.thumb.background"],
            ),
            (&selection, &["selection.background"]),
        ];
        let colors = colors.into_iter().flat_map(|(color, uses)| {
            let color = Value::from(color);
            uses.iter()
                .map(move |part| (part.to_string(), color.clone()))
        });
        let own = self.own.iter().flat_map(|(color, uses)| {
            let color = Value::from(*color);
            uses.iter()
                .map(move |part| (part.to_string(), color.clone()))
        });
        let colors: Map<String, Value> = colors.chain(own).collect();
        let [keyword, text, number, function, comment, table] = self.sql_colors();
        let syntax = json!({
                "attribute": style(self.yellow), "boolean": style(number),
                "comment": { "color": comment, "font_style": "italic" },
                "comment.doc": { "color": comment, "font_style": "italic" },
                "constant": style(number), "constructor": style(function),
                "embedded": style(self.text), "function": style(function),
                "keyword": style(keyword), "number": style(number),
                "operator": style(self.text), "property": style(self.text),
                "string": style(text), "string.escape": style(self.cyan),
                "string.regex": style(self.cyan), "string.special": style(self.cyan),
                "string.special.symbol": style(self.cyan), "tag": style(self.blue),
                "title": style(self.blue), "type": style(table),
                "variable": style(self.text), "variable.special": style(self.red),
                "emphasis": { "font_style": "italic" }, "emphasis.strong": { "font_weight": 700 },
                "link_text": style(self.accent), "link_uri": style(self.accent),
                "text.literal": style(text), "text.code.span": style(text),
        });
        let highlight = json!({
            "editor.foreground": self.text, "editor.background": self.background,
            "editor.active_line.background": self.active_line(),
            "editor.line_number": self.muted, "editor.active_line_number": self.text,
            "editor.invisible": format!("{}66", self.muted),
            "conflict": self.orange, "created": self.green, "deleted": self.red,
            "hidden": self.muted, "hint": self.purple, "modified": self.yellow,
            "predictive": self.muted, "warning": self.yellow, "error": self.red,
            "info": self.blue, "success": self.green,
            "syntax": syntax,
        });
        let config = json!({
            "name": format!("{} {mode}", self.name),
            "mode": mode,
            "colors": colors,
            "highlight": highlight,
        });
        let config: ThemeConfig = serde_json::from_value(config).expect("the scheme is valid");
        debug_assert_eq!(config.mode == ThemeMode::Dark, self.dark);
        Rc::new(config)
    }
}

#[cfg(test)]
mod tests {
    use super::{DARK, LIGHT, Scheme};

    fn luminance(color: &str) -> f64 {
        let part = |at: usize| {
            let value = u8::from_str_radix(&color[at..at + 2], 16).unwrap();
            let value = f64::from(value) / 255.;
            match value <= 0.03928 {
                true => value / 12.92,
                false => ((value + 0.055) / 1.055).powf(2.4),
            }
        };
        0.2126 * part(1) + 0.7152 * part(3) + 0.0722 * part(5)
    }

    fn contrast(one: &str, other: &str) -> f64 {
        let (one, other) = (luminance(one), luminance(other));
        (one.max(other) + 0.05) / (one.min(other) + 0.05)
    }

    #[test]
    fn colors_that_mean_something_differ() {
        for scheme in LIGHT.iter().chain(DARK) {
            let id = scheme.id;
            // The first ones and the last: comments may be like something else.
            let [keyword, text, number, function, _, table] = scheme.sql_colors();
            for other in [keyword, text, number, function] {
                assert_ne!(table, other, "tables in {id}");
            }
            assert_ne!(keyword, text, "{id}");
            let config = scheme.config();
            let of = |color: &Option<gpui_kit::SharedString>| color.clone().unwrap();
            let (menu, hovered) = (of(&config.colors.popover), of(&config.colors.accent));
            let contrast = contrast(&hovered, &menu);
            assert!(
                contrast > 1.08,
                "menus of {id} {}: {contrast:.2}",
                scheme.dark
            );
        }
    }

    #[test]
    fn all_text_can_be_read() {
        let mut poor = Vec::new();
        for (dark, schemes) in [(false, LIGHT), (true, DARK)] {
            for scheme in schemes {
                assert_eq!(scheme.dark, dark, "{}", scheme.id);
                // Every key and color is one that the theme knows.
                let config = scheme.config();
                assert!(config.highlight.is_some());
                let mut check = |what: &str, text: &str, on: &str| {
                    let contrast = contrast(text, on);
                    if contrast < 4.5 {
                        poor.push(format!("{} {dark} {what}: {contrast:.2}", scheme.id));
                    }
                };
                let Scheme {
                    background, bar, ..
                } = scheme;
                check("text", scheme.text, scheme.raised);
                let of = |colors: Option<&str>| colors.unwrap().to_owned();
                let hovered = of(config.colors.accent.as_deref());
                check("text under the mouse", scheme.text, &hovered);
                check("muted on bar", scheme.muted, bar);
                check("the line of the caret", scheme.text, scheme.active_line());
                check("on accent", scheme.on_accent, scheme.accent);
                for color in [
                    scheme.muted,
                    scheme.accent,
                    scheme.red,
                    scheme.orange,
                    scheme.yellow,
                    scheme.green,
                    scheme.cyan,
                    scheme.blue,
                    scheme.purple,
                ] {
                    check(color, color, background);
                }
            }
        }
        assert!(poor.is_empty(), "{poor:#?}");
    }
}
