//! The color schemes that come with Otterbase. Each is a handful of colors
//! from which all others follow.
//!
//! Solarized (Ethan Schoonover), Nord (Sven Greb), Gruvbox (Pavel Pertsev),
//! and Catppuccin are under the MIT licence. Some shades are stronger here
//! than in the originals, so that small text can be read well.

use std::rc::Rc;

use gpui_kit::component::{ThemeConfig, ThemeMode};
use serde_json::{Map, Value, json};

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
}

pub const LIGHT: &[Scheme] = &[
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
    },
];

pub const DARK: &[Scheme] = &[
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
    },
];

impl Scheme {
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
        let colors: Map<String, Value> = colors.collect();
        let syntax = json!({
                "attribute": style(self.yellow), "boolean": style(self.orange),
                "comment": { "color": self.muted, "font_style": "italic" },
                "comment.doc": { "color": self.muted, "font_style": "italic" },
                "constant": style(self.orange), "constructor": style(self.blue),
                "embedded": style(self.text), "function": style(self.blue),
                "keyword": style(self.purple), "number": style(self.orange),
                "operator": style(self.text), "property": style(self.text),
                "string": style(self.green), "string.escape": style(self.cyan),
                "string.regex": style(self.cyan), "string.special": style(self.cyan),
                "string.special.symbol": style(self.cyan), "tag": style(self.blue),
                "title": style(self.blue), "type": style(self.cyan),
                "variable": style(self.text), "variable.special": style(self.red),
                "emphasis": { "font_style": "italic" }, "emphasis.strong": { "font_weight": 700 },
                "link_text": style(self.accent), "link_uri": style(self.accent),
                "text.literal": style(self.green), "text.code.span": style(self.green),
        });
        let highlight = json!({
            "editor.foreground": self.text, "editor.background": self.background,
            "editor.active_line.background": self.bar,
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
                check("muted on bar", scheme.muted, bar);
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
