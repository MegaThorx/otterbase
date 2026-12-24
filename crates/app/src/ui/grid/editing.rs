//! Changing cells and rows. Nothing here talks to the server; see `saving`.

use std::sync::Arc;

use gpui_kit::*;
use otterbase_core::{
    Stored, TypeCategory,
    data::{NewValue, delimited},
};

use super::{
    GridEvent, GridView,
    cell_editor::{CellEditor, Opening, Then},
    edits::{Edits, RowId},
    model::Cell,
    selection::Unit,
};
use crate::ui;

/// Longer text is edited in the panel, where all of it can be seen.
const MAX_INLINE: usize = 1000;

/// What a copied block of cells looks like for another grid, which can tell
/// NULL from empty text.
pub(super) type CopiedCells = Vec<Vec<Option<Stored>>>;

/// The way the server writes a value the user may write differently.
pub(super) fn normal(category: TypeCategory, text: String) -> String {
    if category == TypeCategory::Boolean {
        match text.trim().to_ascii_lowercase().as_str() {
            "true" | "t" | "yes" | "y" | "on" | "1" => return "t".into(),
            "false" | "f" | "no" | "n" | "off" | "0" => return "f".into(),
            _ => {}
        }
    }
    text
}

/// A value somebody typed or pasted. Only text can be empty.
pub(super) fn entered(category: TypeCategory, text: String) -> NewValue {
    match text.is_empty() && category != TypeCategory::Text {
        true => NewValue::Null,
        false => NewValue::Text(normal(category, text)),
    }
}

impl GridView {
    /// Why no row can be changed.
    pub(super) fn why_fixed(&self, _: &App) -> Option<SharedString> {
        if self.is_group {
            return Some("Groups can't be changed.".into());
        }
        match &self.source {
            Some(source) => source.target.as_ref().err().cloned(),
            None => Some(
                self.fixed
                    .clone()
                    .unwrap_or_else(|| "The table behind these rows isn't known yet.".into()),
            ),
        }
    }

    /// Why this cell can't be changed.
    pub(super) fn why_locked(&self, row: RowId, column: usize, cx: &App) -> Option<SharedString> {
        if let Some(why) = self.why_fixed(cx) {
            return Some(why);
        }
        if self.work.is_some() {
            return Some("Wait until this is done.".into());
        }
        if self.model(cx).edits.is_deleted(row) {
            return Some("This row will be deleted. Undo that first.".into());
        }
        let is_new = matches!(row, RowId::New(_));
        self.source.as_ref()?.locked(column, is_new)
    }

    /// Says why something didn't happen.
    pub(super) fn refuse(&mut self, why: impl Into<SharedString>, cx: &mut Context<Self>) {
        let before = match self.refused.take() {
            Some((_, before)) => Some(before),
            None => (!self.is_failure).then(|| self.status.clone()),
        };
        self.set_status(why, true, cx);
        self.refused = before.map(|before| (self.head_cell(cx), before));
    }

    pub(super) fn head_cell(&self, cx: &App) -> Option<(RowId, usize)> {
        let grid = self.grid(cx);
        let (row, place) = grid.selection.head()?;
        let column = grid.model.shown.get(place)?.column;
        Some((grid.model.row_id(row)?, column))
    }

    /// Opens an editor in the current cell. With `typed`, that replaces the
    /// value.
    pub fn edit_cell(
        &mut self,
        typed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_group {
            return self.drill_down(cx);
        }
        let Some((row, column)) = self.head_cell(cx) else {
            return;
        };
        let model = self.model(cx);
        let category = model.category(column);
        let text = model.cell(row, column).text();
        let is_large = matches!(
            category,
            TypeCategory::Json | TypeCategory::Xml | TypeCategory::Binary | TypeCategory::Array
        ) || text
            .is_some_and(|text| text.len() > MAX_INLINE || text.contains(char::is_control))
            || model.is_cut(row, column);
        if let Some(why) = self.why_locked(row, column, cx) {
            // It can still be looked at.
            if is_large && typed.is_none() && !self.has_panel {
                self.toggle_panel(window, cx);
            }
            return self.refuse(why, cx);
        }
        if is_large && (typed.is_none() || category == TypeCategory::Binary) {
            if !self.has_panel {
                self.toggle_panel(window, cx);
            }
            self.panel
                .update(cx, |panel, cx| panel.edit_value(window, cx));
            return;
        }
        let model = self.model(cx);
        let choices = self.choices(column, cx);
        let text = match model.cell(row, column).text() {
            Some("t") if category == TypeCategory::Boolean => Some("true".to_owned()),
            Some("f") if category == TypeCategory::Boolean => Some("false".to_owned()),
            text => text.map(str::to_owned),
        };
        let opening = Opening {
            row,
            column,
            category,
            type_name: model.columns[column].info.type_name.clone(),
            text,
            typed,
            choices,
        };
        let view = cx.weak_entity();
        let editor = cx.new(|cx| CellEditor::new(opening, view, window, cx));
        self.change_grid(cx, |grid| grid.editor = Some(editor));
    }

    /// The only values a column can have, if there are few.
    pub(super) fn choices(&self, column: usize, cx: &App) -> Vec<SharedString> {
        if self.model(cx).category(column) == TypeCategory::Boolean {
            return vec!["true".into(), "false".into()];
        }
        let labels = self
            .source
            .as_ref()
            .and_then(|source| source.labels(column));
        let labels = labels.into_iter().flatten();
        labels.map(|label| label.clone().into()).collect()
    }

    /// Called by the editor of a cell when it is done. `None` leaves the value
    /// alone.
    pub(super) fn finish_edit(
        &mut self,
        (row, column): (RowId, usize),
        value: Option<String>,
        then: Then,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.grid(cx).editor.clone();
        if editor.is_none_or(|editor| editor.read(cx).place() != (row, column)) {
            return;
        }
        self.change_grid(cx, |grid| grid.editor = None);
        if let Some(value) = value {
            let value = entered(self.model(cx).category(column), value);
            self.set_values(vec![(row, column, value)], cx);
        }
        self.go(then, false, cx);
        if focus {
            cx.focus_self(window);
        }
    }

    /// Lets a function change the edits, and shows the result.
    pub(super) fn change_edits(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Edits)) {
        self.change_grid(cx, |grid| {
            change(Arc::make_mut(&mut grid.model.edits));
            grid.failed.clear();
        });
        if !self.has_changes(cx) {
            self.problem = None;
        }
        self.conflicts.clear();
        cx.emit(GridEvent::Changed);
        cx.notify();
    }

    /// Gives cells new values, as one step for undo. Those that can't be
    /// changed are left out, and the user is told.
    pub(super) fn set_values(
        &mut self,
        values: Vec<(RowId, usize, NewValue)>,
        cx: &mut Context<Self>,
    ) {
        let mut why = None;
        let mut left_out = 0;
        let mut accepted = Vec::new();
        // Columns are asked once, not once per cell.
        let mut locked: std::collections::HashMap<(bool, usize), Option<SharedString>> =
            std::collections::HashMap::new();
        for (row, column, value) in values {
            let is_new = matches!(row, RowId::New(_));
            let reason = if self.model(cx).edits.is_deleted(row) {
                self.why_locked(row, column, cx)
            } else {
                locked
                    .entry((is_new, column))
                    .or_insert_with(|| self.why_locked(row, column, cx))
                    .clone()
            };
            if let Some(reason) = reason {
                left_out += 1;
                why = Some(reason);
                continue;
            }
            let model = self.model(cx);
            let is_original = match row {
                RowId::Read(number) if !model.is_cut_originally(number, column) => {
                    // The same text can be another value, if the column takes any kind.
                    match &value {
                        NewValue::Stored(value) => {
                            model.stored(number, column).as_ref() == Some(value)
                        }
                        value => NewValue::from(model.original(number, column)) == *value,
                    }
                }
                RowId::Read(_) => false,
                RowId::New(_) => value == NewValue::Default,
            };
            accepted.push((row, column, (!is_original).then_some(value)));
        }
        if !accepted.is_empty() {
            self.change_edits(cx, |edits| edits.set(accepted));
        }
        if let Some(why) = why {
            let why = match left_out {
                1 => why,
                count => format!(
                    "{} left as they were. {why}",
                    ui::count(count, "cell", "cells")
                )
                .into(),
            };
            self.refuse(why, cx);
        }
    }

    /// Every selected cell.
    fn selected_cells(&self, cx: &App) -> Vec<(RowId, usize)> {
        let grid = self.grid(cx);
        let (rows, columns) = self.size(cx);
        let places = grid.selection.columns(columns);
        let mut cells = Vec::new();
        for row in grid.selection.rows(rows) {
            let Some(id) = grid.model.row_id(row) else {
                continue;
            };
            let selected = places
                .iter()
                .filter(|place| grid.selection.contains(row, **place));
            cells.extend(selected.map(|place| (id, grid.model.shown[*place].column)));
        }
        cells
    }

    pub fn selected_rows(&self, cx: &App) -> Vec<RowId> {
        let grid = self.grid(cx);
        let rows = grid.selection.rows(grid.model.rows());
        rows.into_iter()
            .filter_map(|row| grid.model.row_id(row))
            .collect()
    }

    /// Fills the selected cells with NULL or their default.
    pub fn fill(&mut self, value: NewValue, cx: &mut Context<Self>) {
        if let Some(why) = self.why_fixed(cx) {
            return self.refuse(why, cx);
        }
        if value == NewValue::Null {
            let nullable = |view: &Self, column: usize| {
                let known = view
                    .source
                    .as_ref()
                    .and_then(|source| source.column(column));
                known.is_none_or(|column| column.nullable)
            };
            let cells = self.selected_cells(cx);
            if let [(_, column)] = cells[..]
                && !nullable(self, column)
            {
                let name = &self.model(cx).columns[column].info.name;
                return self.refuse(format!("{name} can't be NULL."), cx);
            }
        }
        let cells = self.selected_cells(cx).into_iter();
        let values = cells.map(|(row, column)| (row, column, value.clone()));
        self.set_values(values.collect(), cx);
    }

    /// The delete key: rows if whole rows are selected, otherwise the values
    /// of the cells.
    pub fn clear_selected(&mut self, cx: &mut Context<Self>) {
        match self.grid(cx).selection.unit() {
            Unit::Rows => self.delete_rows(cx),
            _ => self.fill(NewValue::Null, cx),
        }
    }

    fn why_no_new_rows(&self, cx: &App) -> Option<SharedString> {
        if let Some(why) = self.why_fixed(cx) {
            return Some(why);
        }
        if self.work.is_some() {
            return Some("Wait until this is done.".into());
        }
        let may_insert = self.source.as_ref()?.details.may_insert;
        (!may_insert).then(|| "You don't have permission to add rows.".into())
    }

    /// Adds an empty row and starts to fill it in.
    pub fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(why) = self.why_no_new_rows(cx) {
            return self.refuse(why, cx);
        }
        self.change_edits(cx, |edits| drop(edits.add_rows(vec![Default::default()])));
        let model = self.model(cx);
        let row = model.edits.new_rows().len() - 1;
        let is_open = |column: usize| {
            let source = self.source.as_ref();
            source.is_some_and(|source| {
                source.locked(column, true).is_none()
                    && source.column(column).is_some_and(|known| {
                        known.default.is_none()
                            && known.generated == otterbase_core::catalog::Generated::No
                    })
            })
        };
        let place = model.shown.iter().position(|shown| is_open(shown.column));
        self.select_cell(row, place.unwrap_or_default(), cx);
        cx.focus_self(window);
    }

    /// Copies the selected rows into new ones. Keys that the server fills in
    /// are left to it.
    pub fn duplicate_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(why) = self.why_no_new_rows(cx) {
            return self.refuse(why, cx);
        }
        let rows = self.selected_rows(cx);
        if rows.is_empty() {
            return self.refuse("Select the rows to duplicate first.", cx);
        }
        let Some(source) = &self.source else {
            return;
        };
        let key = source.details.keys.first().cloned().unwrap_or_default();
        let columns: Vec<_> = (0..source.columns.len())
            .filter(|column| {
                let Some(known) = source.column(*column) else {
                    return false;
                };
                let is_filled = known.default.is_some()
                    || known.generated != otterbase_core::catalog::Generated::No;
                source.locked(*column, true).is_none() && !(is_filled && key.contains(&known.name))
            })
            .collect();
        let cells = rows.iter().flat_map(|row| {
            let row = *row;
            columns.iter().map(move |column| (row, *column))
        });
        let cells = cells.collect();
        let columns = columns.clone();
        self.with_whole_values(cells, window, cx, move |this, window, cx| {
            let model = this.model(cx);
            let copies = rows.iter().map(|row| model.values(*row, &columns));
            let copies: Vec<_> = copies.collect();
            let first = model.edits.new_rows().len();
            let count = copies.len();
            this.change_edits(cx, |edits| drop(edits.add_rows(copies)));
            this.change_grid(cx, |grid| {
                grid.selection.select(Unit::Rows, first, 0);
                grid.selection.extend(first + count - 1, 0);
            });
            this.reveal(first, 0, cx);
            cx.focus_self(window);
        });
    }

    pub fn delete_rows(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.why_fixed(cx) {
            return self.refuse(why, cx);
        }
        let mut rows = self.selected_rows(cx);
        let may_delete = self
            .source
            .as_ref()
            .is_some_and(|source| source.details.may_delete);
        if !may_delete {
            rows.retain(|row| matches!(row, RowId::New(_)));
            if rows.is_empty() {
                return self.refuse("You don't have permission to delete rows.", cx);
            }
        }
        if self.work.is_some() {
            return self.refuse("Wait until this is done.", cx);
        }
        self.change_edits(cx, |edits| edits.delete_rows(rows));
        let (count, _) = self.size(cx);
        if count == 0 {
            self.change_grid(cx, |grid| grid.selection.clear());
        }
    }

    /// Takes back what was done to the selected rows.
    pub fn revert_rows(&mut self, cx: &mut Context<Self>) {
        let rows = self.selected_rows(cx);
        if self.work.is_none() {
            self.change_edits(cx, |edits| {
                let new: Vec<_> = rows
                    .iter()
                    .copied()
                    .filter(|row| matches!(row, RowId::New(_)))
                    .collect();
                edits.revert_rows(rows);
                edits.delete_rows(new);
            });
        }
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        if self.work.is_none() {
            self.change_edits(cx, Edits::undo);
        }
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        if self.work.is_none() {
            self.change_edits(cx, Edits::redo);
        }
    }

    /// Forgets every change that isn't saved.
    pub fn discard(&mut self, cx: &mut Context<Self>) {
        if self.work.is_none() {
            self.change_edits(cx, Edits::clear);
        }
    }

    /// Pastes cells over the selection, or as new rows.
    pub fn paste(&mut self, as_rows: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(why) = self.why_fixed(cx) {
            return self.refuse(why, cx);
        }
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        let exact = item
            .metadata()
            .and_then(|metadata| serde_json::from_str::<CopiedCells>(metadata).ok());
        let text = item.text().unwrap_or_default();
        let read = cx.background_spawn(async move {
            if let Some(cells) = exact {
                return cells;
            }
            // Text without any tab or line break is one value, quotes and all.
            if !text.contains(['\t', '\n', '\r']) {
                return vec![vec![Some(text.into())]];
            }
            let rows = delimited::parse(&text, '\t').into_iter();
            let cell = |field: delimited::Field| match field.text.is_empty() && !field.quoted {
                true => None,
                false => Some(field.text.into()),
            };
            rows.map(|row| row.into_iter().map(cell).collect())
                .collect()
        });
        cx.spawn_in(window, async move |this, cx| {
            let cells = read.await;
            let _ = this.update(cx, |this, cx| this.put(cells, as_rows, cx));
        })
        .detach();
    }

    fn put(&mut self, cells: CopiedCells, as_rows: bool, cx: &mut Context<Self>) {
        // Text that was empty is only sure to be NULL for other types.
        let source = self.source.as_ref();
        let keeps_kind = source.is_some_and(|source| source.dialect.has_dynamic_types());
        let value = |category, cell: Option<Stored>| match cell {
            Some(value) if keeps_kind && value.storage.is_some() => NewValue::Stored(value),
            Some(value) => entered(category, value.text),
            None => NewValue::Null,
        };
        let grid = self.grid(cx);
        let model = &grid.model;
        let (rows, columns) = self.size(cx);
        let selection = &grid.selection;
        if let ([row], false) = (&cells[..], as_rows)
            && let [cell] = &row[..]
            && selection.is_range(rows, columns)
        {
            let values = self
                .selected_cells(cx)
                .into_iter()
                .map(|(row, column)| (row, column, value(model.category(column), cell.clone())));
            return self.set_values(values.collect(), cx);
        }
        let start = match as_rows || selection.is_empty() {
            true => None,
            false => selection
                .rows(rows)
                .first()
                .copied()
                .zip(selection.columns(columns).first().copied()),
        };
        let (first_row, first_column) = start.unwrap_or((rows, 0));
        let mut cells = cells;
        // Rows copied with their header find the columns by name.
        let mut order: Vec<usize> = (first_column..columns)
            .map(|place| model.shown[place].column)
            .collect();
        if start.is_none()
            && let Some(header) = cells.first()
        {
            let named: Option<Vec<_>> = header
                .iter()
                .map(|name| model.column_by_key(name.as_deref()?))
                .collect();
            if let Some(named) = named {
                order = named;
                cells.remove(0);
            }
        }
        let mut values = Vec::new();
        let mut added = Vec::new();
        for (ix, row) in cells.into_iter().enumerate() {
            let pairs = order.iter().copied().zip(row);
            match model.row_id(first_row + ix) {
                Some(id) if start.is_some() => values.extend(
                    pairs.map(|(column, cell)| (id, column, value(model.category(column), cell))),
                ),
                _ => added.push(
                    pairs
                        .map(|(column, cell)| (column, value(model.category(column), cell)))
                        .collect::<Vec<_>>(),
                ),
            }
        }
        if !added.is_empty()
            && let Some(why) = self.why_no_new_rows(cx)
        {
            self.refuse(why, cx);
            added.clear();
        }
        let count = added.len();
        let Some(source) = &self.source else {
            return;
        };
        let added: Vec<_> = added
            .into_iter()
            .map(|row| {
                let row = row.into_iter();
                row.filter(|(column, _)| source.locked(*column, true).is_none())
                    .collect()
            })
            .collect();
        if !values.is_empty() {
            self.set_values(values, cx);
        }
        if count > 0 {
            let first = self.model(cx).edits.new_rows().len();
            self.change_edits(cx, |edits| drop(edits.add_rows(added)));
            self.change_grid(cx, |grid| {
                grid.selection.select(Unit::Rows, first, 0);
                grid.selection.extend(first + count - 1, 0);
            });
            self.reveal(first, 0, cx);
            let rows = ui::count(count, "row was", "rows were");
            self.set_status(
                format!("{rows} added at the top. Not saved yet."),
                false,
                cx,
            );
        }
    }

    /// The value of the current cell, for filters and the like.
    pub(super) fn head_value(&self, cx: &App) -> Option<(usize, Option<String>)> {
        let (row, column) = self.head_cell(cx)?;
        match self.model(cx).cell(row, column) {
            Cell::Default => None,
            cell => Some((column, cell.text().map(str::to_owned))),
        }
    }
}
