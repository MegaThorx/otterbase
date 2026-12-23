//! Widths, order, and visibility of columns, and going to a row.

use std::cell::Cell;

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        input::{Input, InputState},
        v_flex,
    },
    prelude::*,
    *,
};

use super::{GridEvent, GridView};
use crate::ui;

/// Measuring text takes time, and few people see more columns at first.
const FITTED_COLUMNS: usize = 40;

impl GridView {
    /// Where a column is on the screen, unless it is hidden.
    pub(super) fn place_of(&self, column: usize, cx: &App) -> Option<usize> {
        let shown = &self.model(cx).shown;
        shown.iter().position(|shown| shown.column == column)
    }

    pub fn hide_column(&mut self, column: usize, cx: &mut Context<Self>) {
        if let Some(place) = self.place_of(column, cx) {
            self.change_columns(cx, |model| model.hide(place));
        }
    }

    /// Hides those that are selected, or the one with the current cell.
    pub fn hide_selected(&mut self, cx: &mut Context<Self>) {
        let model = self.model(cx);
        let places = self.grid(cx).selection.columns(model.shown.len());
        self.change_columns(cx, |model| {
            for place in places.into_iter().rev() {
                model.hide(place);
            }
        });
    }

    pub fn show_column(&mut self, column: usize, cx: &mut Context<Self>) {
        self.change_columns(cx, |model| model.show(column));
    }

    pub fn show_all_columns(&mut self, cx: &mut Context<Self>) {
        self.change_columns(cx, |model| {
            for column in model.hidden() {
                model.show(column);
            }
        });
    }

    pub fn toggle_frozen(&mut self, column: usize, cx: &mut Context<Self>) {
        if let Some(place) = self.place_of(column, cx) {
            self.change_columns(cx, |model| model.toggle_frozen(place));
        }
    }

    /// Makes columns as wide as their values, `None` for all of them.
    pub fn fit_columns(
        &mut self,
        column: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let grid = self.grid(cx);
        let widths: Vec<_> = (0..grid.model.shown.len())
            .map(|place| match column {
                Some(column) if grid.model.shown[place].column != column => {
                    grid.model.shown[place].width
                }
                _ => grid.fitting_width(place, window, cx).max(px(40.)),
            })
            .collect();
        self.change_model(cx, |model| {
            for (shown, width) in model.shown.iter_mut().zip(widths) {
                shown.width = width;
            }
        });
        self.table.update(cx, |table, cx| table.refresh(cx));
        cx.emit(GridEvent::Changed);
    }

    /// Makes new columns as wide as their first values, within reason.
    pub(super) fn fit_new_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let grid = self.grid(cx);
        let count = grid.model.shown.len().min(FITTED_COLUMNS);
        let widths: Vec<_> = (0..count)
            .map(|place| {
                let width = grid.fitting_width(place, window, cx);
                width.clamp(px(80.), px(280.))
            })
            .collect();
        self.change_grid(cx, |grid| {
            grid.needs_fit = false;
            for (shown, width) in grid.model.shown.iter_mut().zip(widths) {
                shown.width = width;
            }
        });
        self.table.update(cx, |table, cx| table.refresh(cx));
    }

    /// Asks for a row number.
    pub fn ask_for_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let number = cx.new(|cx| InputState::new(window, cx).placeholder("Row number"));
        let this = cx.weak_entity();
        let first = Cell::new(true);
        let loaded = self.model(cx).rows();
        let has_more = self.grid(cx).is_waiting_for_more();
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                number.update(cx, |number, cx| number.focus(window, cx));
            }
            let (this, entered) = (this.clone(), number.clone());
            let hint = match has_more {
                true => format!(
                    "{} are loaded. For a later one, the rows before it are loaded first.",
                    ui::count(loaded, "row", "rows")
                ),
                false => format!("There are {}.", ui::count(loaded, "row", "rows")),
            };
            dialog
                .title("Go to row")
                .w(px(360.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&number).aria_label("Row number"))
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(hint),
                        ),
                )
                .footer(ui::dialog_footer("Go"))
                .on_ok(move |_, window, cx| {
                    let text = entered.read(cx).value().replace([',', '.', ' '], "");
                    let Ok(row) = text.parse::<usize>() else {
                        return false;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.target_row = Some(row.max(1) - 1);
                        this.follow_target(cx);
                        cx.focus_self(window);
                    });
                    true
                })
        });
    }

    /// Goes to the row the user asked for once it is loaded, and loads more
    /// until then.
    pub(super) fn follow_target(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.target_row else {
            return;
        };
        let rows = self.model(cx).rows();
        if row >= rows && self.grid(cx).is_waiting_for_more() {
            self.table
                .update(cx, |table, _| table.delegate_mut().fetch_more());
            return;
        }
        self.target_row = None;
        if rows > 0 {
            let column = self
                .grid(cx)
                .selection
                .head()
                .map_or(0, |(_, column)| column);
            self.select_cell(row.min(rows - 1), column, cx);
        }
    }
}
