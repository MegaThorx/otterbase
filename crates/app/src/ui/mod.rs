//! Pieces that several features show.

mod assets;
mod buttons;
mod chart;
mod choice;
pub mod diagram;
mod dialog;
pub mod diff;
mod dragged;
mod drawer;
mod edges;
mod empty;
mod environment;
mod frame;
pub mod grid;
mod look;
mod marks;
pub mod menus;
mod names;
mod note;
mod records;
mod results;
mod statements;
mod time;

use gpui_kit::{component::ActiveTheme as _, prelude::*, *};
use otterbase_core::ConnectionColor;

pub use assets::Assets;
#[allow(unused_imports, reason = "for the pages")]
pub use buttons::{
    Observed, button, danger_button, ghost_button, icon_button, icon_toggle, plain_button,
    primary_button, segment, segments, select_button, toggle,
};
pub use chart::{ChartView, chart_theme, series_color};
pub use choice::Choice;
pub use dialog::{
    ask_text, checkbox, danger_footer, dialog_footer, dialog_footer_with, footer, hold_focus,
    open_dialog,
};
pub use dragged::{DragPreview, DraggedObject};
pub use drawer::{Drawer, drawer_buttons, open_drawer, room};
pub use edges::{edge, h_resizable, side_edge, v_resizable};
pub use empty::{SHOW_OTTERS, Scene, empty, otter, welcome};
pub use environment::{ENVIRONMENTS, environment_name, environment_tag, environment_tint};
#[allow(unused_imports, reason = "for the pages")]
pub use frame::{
    bar, card, field, form_row, gap, list_head, list_row, round_corners, search_field,
};
pub use grid::ResultGrid;
pub use look::contrast;
pub use look::{ActiveLook, BASE, CODE_FONT, Letters, Look, TEXT_FONT, load_fonts, size};
pub use marks::{Tone, icon_color, keys, keys_of, tag};
pub use names::{ddl, dialect, sql_name};
pub use note::{NoteKind, banner, banner_with, code_block, copy_button, note};
pub use records::{
    Record, RecordColumn, RecordTable, RecordTableExt, record_key, record_table, record_view,
};
pub use results::{Results, TableLoad};
pub use statements::{StatementRow, statement_details, statement_head, statement_row};
pub use time::{clock, duration, full_moment, moment, today};

/// `1234567` as `1,234,567`.
pub fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `512 bytes`, `1.5 MB`, with 1024 bytes to a kilobyte as the server counts.
pub fn bytes(number: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if number < 1024 {
        return format!("{number} bytes");
    }
    let mut value = number as f64 / 1024.;
    let mut unit = 0;
    // Rounding must not give 1024 of anything.
    while value >= 1023.5 && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    let digits = usize::from(value < 9.95);
    format!("{value:.digits$} {}", UNITS[unit])
}

/// `1 row`, `2,000 rows`.
pub fn count(number: usize, one: &str, many: &str) -> String {
    let noun = if number == 1 { one } else { many };
    format!("{} {noun}", grouped(number))
}

/// The color a user gave a connection.
pub fn color_dot(color: ConnectionColor, cx: &App) -> impl IntoElement + use<> {
    div()
        .size_2()
        .flex_shrink_0()
        .rounded_full()
        .bg(connection_color(color, cx))
}

pub fn connection_color(color: ConnectionColor, cx: &App) -> Hsla {
    let theme = cx.theme();
    match color {
        ConnectionColor::Red => theme.red,
        ConnectionColor::Orange => theme.red.blend(theme.yellow.opacity(0.5)),
        ConnectionColor::Yellow => theme.yellow,
        ConnectionColor::Green => theme.green,
        ConnectionColor::Blue => theme.blue,
        ConnectionColor::Purple => theme.magenta,
        ConnectionColor::Gray => theme.muted_foreground,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn groups_digits() {
        assert_eq!(super::grouped(0), "0");
        assert_eq!(super::grouped(999), "999");
        assert_eq!(super::grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn sizes() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1023, "1023 bytes"),
            (8192, "8.0 KB"),
            (1_048_575, "1.0 MB"),
            (52_428_800, "50 MB"),
            (u64::MAX, "16384 PB"),
        ] {
            assert_eq!(super::bytes(bytes), text);
        }
    }

    #[test]
    fn counts() {
        assert_eq!(super::count(1, "row", "rows"), "1 row");
        assert_eq!(super::count(2000, "row", "rows"), "2,000 rows");
    }
}
