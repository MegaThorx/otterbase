//! Pieces that several features show.

mod chart;
mod dialog;
mod environment;
pub mod grid;
mod note;
mod records;
mod results;
mod statements;
mod time;

use gpui_kit::{component::ActiveTheme as _, prelude::*, *};
use otterbase_core::ConnectionColor;

pub use chart::{ChartView, chart_theme, series_color};
pub use dialog::{ask_text, checkbox, dialog_footer, hold_focus};
pub use environment::{ENVIRONMENTS, environment_name, environment_tag, environment_tint};
pub use grid::ResultGrid;
pub use note::{banner, code_block, copy_button};
pub use records::{
    Record, RecordColumn, RecordTable, RecordTableExt, record_key, record_table, record_view,
};
pub use results::{Results, TableLoad};
pub use statements::{StatementRow, statement_details, statement_row};
pub use time::{clock, duration, moment};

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
    fn counts() {
        assert_eq!(super::count(1, "row", "rows"), "1 row");
        assert_eq!(super::count(2000, "row", "rows"), "2,000 rows");
    }
}
