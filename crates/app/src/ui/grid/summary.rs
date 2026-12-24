//! What the selected cells add up to.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui_kit::{component::h_flex, prelude::*, *};
use otterbase_core::{
    TypeCategory,
    data::{Decimal, Summarizer, Summary},
};

use super::{GridView, delegate::preview, model::Model, selection::Selection};
use crate::ui;

/// So many cells are summed up without a pause in between.
const CHUNK: usize = 4096;

/// Wait until the selection stops growing.
const PAUSE: Duration = Duration::from_millis(60);

pub struct Totals {
    summary: Summary,
    /// Only numbers and points in time have a smallest and largest value that
    /// says something.
    has_range: bool,
    rows: usize,
}

/// Tells work on another thread that nobody waits for it any more.
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn sum_up(model: &Model, selection: &Selection, stopped: &AtomicBool) -> Option<Totals> {
    let rows = selection.rows(model.rows());
    let columns = selection.columns(model.shown.len());
    let mut summarizer = Summarizer::new();
    let mut has_range = true;
    let mut seen = 0;
    for row in &rows {
        let id = model.row_id(*row)?;
        for place in &columns {
            if !selection.contains(*row, *place) {
                continue;
            }
            seen += 1;
            if seen % CHUNK == 0 && stopped.load(Ordering::Relaxed) {
                return None;
            }
            let column = model.shown[*place].column;
            let category = model.category(column);
            has_range &= matches!(category, TypeCategory::Number | TypeCategory::DateTime);
            summarizer.add(category, model.cell(id, column).text());
        }
    }
    Some(Totals {
        summary: summarizer.finish(),
        has_range,
        rows: rows.len(),
    })
}

/// `1234567.50` as `1,234,567.50`, and `-0` as it is.
fn readable(number: &Decimal) -> String {
    let text = number.to_string();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", text.as_str()),
    };
    let (whole, rest) = match digits.split_once('.') {
        Some((whole, rest)) => (whole, format!(".{rest}")),
        None => (digits, String::new()),
    };
    let mut grouped = String::new();
    for (ix, digit) in whole.chars().enumerate() {
        if ix > 0 && (whole.len() - ix).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("{sign}{grouped}{rest}")
}

impl Totals {
    fn parts(&self) -> Vec<(&'static str, String)> {
        let summary = &self.summary;
        let count = |number: u64| ui::grouped(number as usize);
        let mut parts = Vec::new();
        if let Some(sum) = &summary.sum {
            parts.push(("Sum", readable(sum)));
        }
        if let Some(average) = &summary.average {
            parts.push(("Average", readable(average)));
        }
        if let (true, Some(min), Some(max)) = (self.has_range, &summary.min, &summary.max) {
            parts.push(("Min", preview(min)));
            parts.push(("Max", preview(max)));
        }
        parts.push(("Cells", count(summary.cells)));
        parts.push(("Distinct", count(summary.distinct)));
        if summary.nulls > 0 {
            parts.push(("NULL", count(summary.nulls)));
        }
        if self.rows > 1 {
            parts.push(("Rows", count(self.rows as u64)));
        }
        parts
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        let parts = self.parts().into_iter();
        let parts = parts.map(|(name, value)| format!("{name} {value}"));
        parts.collect::<Vec<_>>().join(" · ")
    }
}

impl GridView {
    pub(super) fn sum_up(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid(cx);
        let (rows, columns) = self.size(cx);
        if !grid.selection.is_range(rows, columns) {
            self.totals = None;
            self.summing = Task::ready(());
            return;
        }
        let (model, selection) = (grid.model.clone(), grid.selection.clone());
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = Stop(stopped.clone());
        self.summing = cx.spawn(async move |this, cx| {
            let _stop = stop;
            cx.background_executor().timer(PAUSE).await;
            let work = async move { sum_up(&model, &selection, &stopped) };
            let totals = cx.background_spawn(work).await;
            let _ = this.update(cx, |this, cx| {
                this.totals = totals;
                cx.notify();
            });
        });
    }

    /// Where the user is in the rows, or what the selected cells add up to.
    pub fn place(&self, cx: &App) -> Option<AnyElement> {
        if let Some(totals) = self.totals_line(cx) {
            return Some(totals.into_any_element());
        }
        let grid = self.grid(cx);
        let (row, _) = grid.selection.head()?;
        let rows = grid.model.rows();
        let more = if grid.is_waiting_for_more() { "+" } else { "" };
        let text = format!(
            "Row {} of {}{more}",
            crate::ui::grouped(row + 1),
            crate::ui::grouped(rows)
        );
        Some(text.into_any_element())
    }

    fn totals_line(&self, _: &App) -> Option<impl IntoElement + use<>> {
        let totals = self.totals.as_ref()?;
        let parts = totals.parts().into_iter().map(|(name, value)| {
            let copied = value.replace(',', "");
            h_flex()
                .id(name)
                .gap_1()
                .cursor_pointer()
                .hover(|part| part.underline())
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new("Click to copy").build(window, cx)
                })
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                })
                .child(name)
                .child(div().font_weight(FontWeight::SEMIBOLD).child(value))
        });
        Some(
            h_flex()
                .id("totals")
                .flex_shrink_0()
                .gap_4()
                .children(parts.collect::<Vec<_>>()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::readable;

    #[test]
    fn groups_digits_exactly() {
        let text = |number: &str| readable(&number.parse().unwrap());
        assert_eq!(text("-1234567.50"), "-1,234,567.50");
        assert_eq!(text("999"), "999");
        assert_eq!(
            text("12345678901234567890.123"),
            "12,345,678,901,234,567,890.123"
        );
    }
}
