//! The colors programs ask for, as they look in the current theme.

use alacritty_terminal::{
    term::color::Colors,
    vte::ansi::{Color, NamedColor, Rgb},
};
use gpui_kit::{App, Hsla, Rgba, component::ActiveTheme as _, rgb};

use crate::ui::ActiveLook as _;

/// The theme's colors for text, background, and cursor.
pub fn palette(cx: &App) -> [Rgb; 3] {
    let look = *cx.look();
    [look.text, look.field, cx.theme().caret].map(to_rgb)
}

fn to_rgb(color: Hsla) -> Rgb {
    let Rgba { r, g, b, .. } = color.to_rgb();
    let [r, g, b] = [r, g, b].map(|part| (part * 255.).round() as u8);
    Rgb { r, g, b }
}

fn from_rgb(color: Rgb) -> Hsla {
    let [r, g, b] = [color.r, color.g, color.b].map(u32::from);
    rgb(r << 16 | g << 8 | b).into()
}

/// The first 16 for dark and light backgrounds. All of them can be read on it.
const DARK: [u32; 16] = [
    0x3b4252, 0xf07178, 0x9ccc65, 0xe6b450, 0x6ab0f3, 0xc792ea, 0x5ccfe6, 0xd0d4dc, 0x7b8496,
    0xff8b92, 0xb8e986, 0xffd173, 0x8cc8ff, 0xddb3ff, 0x8be9fd, 0xffffff,
];
const LIGHT: [u32; 16] = [
    0x24292f, 0xc4272f, 0x2c7a3a, 0x8a6100, 0x0a5fc4, 0x8339b8, 0x0b7285, 0x6e7781, 0x57606a,
    0xa40e26, 0x1a5e2a, 0x6b4a00, 0x0846a0, 0x6420a0, 0x085c6b, 0x1b1f24,
];

/// One of the 256 numbered colors that every terminal has in common.
pub fn indexed(index: u8) -> Rgb {
    let part = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
    match index {
        0..16 => {
            let [_, r, g, b] = DARK[usize::from(index)].to_be_bytes();
            Rgb { r, g, b }
        }
        16..232 => {
            let index = index - 16;
            Rgb {
                r: part(index / 36),
                g: part(index / 6 % 6),
                b: part(index % 6),
            }
        }
        232.. => {
            let gray = 8 + 10 * (index - 232);
            Rgb {
                r: gray,
                g: gray,
                b: gray,
            }
        }
    }
}

/// How a color looks. Programs can change what the numbered ones mean.
pub fn resolve(color: Color, changed: &Colors, cx: &App) -> Hsla {
    let look = *cx.look();
    let index = match color {
        Color::Spec(color) => return from_rgb(color),
        Color::Indexed(index) => usize::from(index),
        Color::Named(name) => name as usize,
    };
    if let Some(color) = changed[index] {
        return from_rgb(color);
    }
    let basic = |index: usize| {
        let colors = if cx.theme().mode.is_dark() {
            DARK
        } else {
            LIGHT
        };
        Hsla::from(rgb(colors[index]))
    };
    match index {
        0..16 => basic(index),
        16..256 => from_rgb(indexed(u8::try_from(index).unwrap_or(u8::MAX))),
        _ if index == NamedColor::Background as usize => look.field,
        _ if index == NamedColor::Cursor as usize => cx.theme().caret,
        _ if index == NamedColor::DimForeground as usize => look.text.opacity(0.65),
        _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&index) => {
            basic(index - NamedColor::DimBlack as usize).opacity(0.65)
        }
        _ => look.text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cube_and_the_grays_are_the_usual_ones() {
        let hex = |index| {
            let Rgb { r, g, b } = indexed(index);
            format!("{r:02x}{g:02x}{b:02x}")
        };
        assert_eq!(hex(16), "000000");
        assert_eq!(hex(208), "ff8700");
        assert_eq!(hex(231), "ffffff");
        assert_eq!(hex(255), "eeeeee");
    }
}
