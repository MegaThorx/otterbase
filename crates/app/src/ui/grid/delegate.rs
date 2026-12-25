use std::{collections::HashSet, rc::Rc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon,
        menu::{ContextMenuExt as _, PopupMenu},
        table::{Column, TableDelegate, TableState},
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use otterbase_core::{ColumnInfo, Query, RowBatch, TypeCategory};

use crate::ui::{self, ActiveLook as _, Letters as _, Scene, size};

use super::{
    GridView,
    cell_editor::CellEditor,
    edits::RowId,
    model::{Cell, Model},
    selection::{Selection, Unit},
};

/// Long values are cut in the grid, so one huge cell can't slow down drawing.
const MAX_CELL_CHARS: usize = 200;

/// How many rows count when a column is fitted to its values.
const FITTED_ROWS: usize = 200;

/// What a header says about a column of a table.
#[derive(Clone, Debug, Default)]
pub struct ColumnNote {
    pub is_key: bool,
    pub is_reference: bool,
    /// Why its values can't be changed.
    pub locked: Option<SharedString>,
    /// More for the tooltip.
    pub details: Vec<SharedString>,
}

/// What the table toolkit asks about the rows, and how cells look.
pub struct ResultGrid {
    pub model: Model,
    pub selection: Selection,
    /// The first counts most. The second part says whether it is descending.
    pub sort: Vec<(usize, bool)>,
    pub notes: Vec<ColumnNote>,
    /// Rows the server refused.
    pub failed: HashSet<RowId>,
    pub editor: Option<Entity<CellEditor>>,
    /// Counts up whenever the rows, the selection, or the edits change.
    pub version: u64,
    /// The left button is down since a cell, a row number, or nothing.
    pub is_dragging: bool,
    /// Whether a column's menu was opened and the pointer hasn't come back since.
    has_header_menu: bool,
    /// The columns are new, so their widths should fit the first rows.
    pub needs_fit: bool,
    /// Set while the server holds more rows back.
    more: Option<Rc<Query>>,
    message: SharedString,
    view: WeakEntity<GridView>,
}

impl ResultGrid {
    pub fn new(view: WeakEntity<GridView>) -> Self {
        Self {
            model: Model::default(),
            selection: Selection::default(),
            sort: Vec::new(),
            notes: Vec::new(),
            failed: HashSet::new(),
            editor: None,
            version: 0,
            is_dragging: false,
            has_header_menu: false,
            needs_fit: false,
            more: None,
            message: SharedString::default(),
            view,
        }
    }

    pub fn start(&mut self, columns: &[ColumnInfo], cut_flags: Option<usize>) {
        let mut model = Model::new(columns);
        model.cut_flags = cut_flags;
        // Running the same query again keeps how it was arranged.
        let is_arranged = model.arrange_columns_like(&self.model);
        self.clear();
        self.model = model;
        self.needs_fit = !is_arranged;
    }

    pub fn show_message(&mut self, message: impl Into<SharedString>) {
        // The columns stay for a while to be compared with the next ones.
        let mut model = Model::new(&[]);
        model.columns = self.model.columns.clone();
        model.frozen = self.model.frozen;
        model.shown = std::mem::take(&mut self.model.shown);
        self.clear();
        self.model = model;
        self.message = message.into();
    }

    fn clear(&mut self) {
        *self = Self {
            version: self.version + 1,
            ..Self::new(self.view.clone())
        };
    }

    pub fn message(&self) -> &SharedString {
        &self.message
    }

    pub fn push(&mut self, batch: RowBatch) {
        self.model.push(batch);
        self.version += 1;
    }

    pub fn set_more(&mut self, query: Option<Rc<Query>>) {
        self.more = query;
    }

    pub fn is_waiting_for_more(&self) -> bool {
        self.more.is_some()
    }

    pub fn fetch_more(&mut self) {
        if let Some(query) = self.more.take() {
            query.fetch_more();
        }
    }

    /// The rows that were read.
    pub fn rows(&self) -> usize {
        self.model.loaded()
    }

    /// Selects with the mouse, as spreadsheets do.
    fn mouse_down(
        &mut self,
        unit: Unit,
        row: usize,
        column: usize,
        modifiers: Modifiers,
        cx: &App,
    ) {
        if modifiers.shift && !self.selection.is_empty() {
            self.selection.extend(row, column);
        } else if modifiers.secondary(cx) {
            self.selection.add(unit, row, column);
        } else {
            self.selection.select(unit, row, column);
        }
        self.is_dragging = true;
        self.version += 1;
    }

    /// Whether it is the row of the current cell, and only that is selected.
    fn is_on(&self, row: usize) -> bool {
        self.selection.head().is_some_and(|(head, _)| head == row)
            && !self
                .selection
                .is_range(self.model.rows(), self.model.shown.len())
    }

    fn background(&self, row: usize, place: usize, id: RowId, cx: &App) -> Option<Hsla> {
        let look = cx.look();
        let model = &self.model;
        let column = model.shown[place].column;
        let mark = if self.failed.contains(&id) || model.edits.is_deleted(id) {
            Some(look.removed)
        } else if let RowId::New(_) = id {
            Some(look.added)
        } else if model.is_changed(id, column) {
            Some(look.changed)
        } else {
            None
        };
        if self.selection.contains(row, place) {
            // Both can be seen at once.
            let selected = look.chosen;
            return Some(mark.map_or(selected, |mark| mark.blend(selected.opacity(0.45))));
        }
        // The rest of the row is easier to follow this way.
        mark.or_else(|| self.is_on(row).then_some(look.chosen))
    }

    fn cell(&self, row: usize, place: usize, cx: &App) -> Div {
        let mut cell = div()
            .size_full()
            .flex()
            .items_center()
            .px_2()
            .overflow_hidden();
        let Some(id) = self.model.row_id(row) else {
            return cell;
        };
        let column = self.model.shown[place].column;
        let background = self.background(row, place, id, cx);
        if let Some(background) = background {
            cell = cell.bg(background);
        }
        if self.selection.head() == Some((row, place)) {
            cell = cell
                .border_2()
                .rounded(px(6.))
                .px(px(6.))
                .border_color(cx.look().accent);
        }
        let muted = match background {
            Some(_) => cx.look().text.opacity(0.8),
            None => cx.look().quiet,
        };
        let text = div()
            .w_full()
            .truncate()
            .when(self.model.edits.is_deleted(id), |text| text.line_through());
        cell.child(match self.model.cell(id, column) {
            Cell::Text(value) => {
                let is_boolean = self.model.category(column) == TypeCategory::Boolean;
                let mut value = match value {
                    "t" if is_boolean => "true".to_owned(),
                    "f" if is_boolean => "false".to_owned(),
                    value => preview(value),
                };
                if self.model.is_cut(id, column) && !value.ends_with('…') {
                    value.push('…');
                }
                text.child(SharedString::from(value))
            }
            Cell::Null => text.text_color(muted).italic().child("NULL"),
            Cell::Default => text
                .text_color(muted)
                .italic()
                .child(self.default_text(column)),
        })
    }

    /// What stands in a cell of a new row that has no value yet.
    fn default_text(&self, column: usize) -> SharedString {
        let is_filled = self.notes.get(column).is_none_or(|note| {
            note.locked.is_some() || note.details.iter().any(|text| text.starts_with("Default"))
        });
        if is_filled { "DEFAULT" } else { "NULL" }.into()
    }

    fn row_number(&self, row: usize, cx: &App) -> Div {
        let theme = cx.theme();
        let id = self.model.row_id(row);
        let text = match id {
            Some(RowId::New(_)) => "new".to_owned(),
            Some(id) if self.model.edits.is_deleted(id) => "−".to_owned(),
            _ => {
                let new = self.model.edits.new_rows().len();
                super::super::grouped((row + 1).saturating_sub(new))
            }
        };
        let is_touched = self.selection.touches_row(row);
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_end()
            .px_2()
            .text_color(match is_touched {
                true => theme.foreground,
                false => theme.muted_foreground,
            })
            .when(is_touched, |cell| cell.bg(cx.look().chosen))
            .when(id.is_some_and(|id| self.failed.contains(&id)), |cell| {
                cell.bg(cx.look().removed)
            })
            .child(SharedString::from(text))
    }

    fn header(&self, place: usize, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let theme = cx.theme();
        let column = self.model.shown[place].column;
        let info = &self.model.columns[column].info;
        let note = self.notes.get(column).cloned().unwrap_or_default();
        let muted = theme.muted_foreground;
        let icon = if note.is_key {
            Some((IconName::KeyRound, cx.look().key))
        } else if note.is_reference {
            Some((IconName::Link2, muted))
        } else {
            None
        };
        let sort = self.sort.iter().position(|(other, _)| *other == column);
        let mut lines: Vec<SharedString> = Vec::new();
        lines.push(match info.type_name.is_empty() {
            true => info.name.clone().into(),
            false => format!("{}  {}", info.name, info.type_name).into(),
        });
        lines.extend(note.details.iter().cloned());
        lines.extend(note.locked.clone());
        let view = self.view.clone();
        let is_right = info.category == TypeCategory::Number;
        div()
            .id(("grid-header", place))
            .group("grid-header")
            .size_full()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .when(is_right, |header| header.justify_end())
            .when(self.selection.touches_column(place), |header| {
                header.bg(theme.accent)
            })
            // The menu opens where the tooltip would be.
            .when(!self.has_header_menu, |header| {
                header.tooltip(move |window, cx| {
                    let lines = lines.clone();
                    Tooltip::element(move |_, _| div().children(lines.iter().cloned()))
                        .build(window, cx)
                })
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|table, _, _, cx| {
                    table.delegate_mut().has_header_menu = true;
                    cx.notify();
                }),
            )
            .on_hover(cx.listener(|table, is_over: &bool, _, cx| {
                if *is_over && table.delegate().has_header_menu {
                    table.delegate_mut().has_header_menu = false;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |table, event: &ClickEvent, _, cx| {
                let modifiers = event.modifiers();
                let grid = table.delegate_mut();
                if grid.selection.unit() != Unit::Columns && modifiers.shift {
                    grid.selection.clear();
                }
                grid.mouse_down(Unit::Columns, 0, place, modifiers, cx);
                grid.is_dragging = false;
                cx.notify();
            }))
            .children(icon.map(|(icon, color)| Icon::new(icon).size_3().text_color(color)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(muted)
                    .title_font()
                    .text_size(size(12.5))
                    .child(SharedString::from(preview(&info.name))),
            )
            .child(
                div()
                    .id(("grid-sort", place))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .rounded(theme.radius / 2.)
                    .text_xs()
                    .hover(|icon| icon.bg(theme.secondary_hover))
                    .map(|icon| match sort {
                        Some(priority) => icon
                            .child(
                                Icon::new(match self.sort[priority].1 {
                                    true => IconName::ArrowDown,
                                    false => IconName::ArrowUp,
                                })
                                .size_3(),
                            )
                            .when(self.sort.len() > 1, |icon| {
                                icon.child((priority + 1).to_string())
                            }),
                        None => icon
                            .invisible()
                            .group_hover("grid-header", |icon| icon.visible())
                            .child(
                                Icon::new(IconName::ChevronsUpDown)
                                    .size_3()
                                    .text_color(muted),
                            ),
                    })
                    .on_click(cx.listener(move |table, event: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        let extend = event.modifiers().shift;
                        let view = table.delegate().view.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.sort_by(column, None, extend, window, cx);
                            });
                        });
                    })),
            )
            .context_menu(move |menu, window, cx| match view.upgrade() {
                Some(view) => super::menus::column(&view, column, menu, window, cx),
                None => menu,
            })
    }
}

/// One line of at most [`MAX_CELL_CHARS`] characters.
pub fn preview(text: &str) -> String {
    let end = text.char_indices().nth(MAX_CELL_CHARS).map(|(ix, _)| ix);
    let short = &text[..end.unwrap_or(text.len())];
    let mut line = if short.contains(char::is_control) {
        short.replace(char::is_control, " ")
    } else {
        short.to_owned()
    };
    if end.is_some() {
        line.push('…');
    }
    line
}

impl TableDelegate for ResultGrid {
    fn columns_count(&self, _: &App) -> usize {
        match self.model.loaded() + self.model.rows() == 0 && !self.message.is_empty() {
            true => 0,
            false => self.model.shown.len() + 1,
        }
    }

    fn rows_count(&self, _: &App) -> usize {
        self.model.rows()
    }

    fn column(&self, ix: usize, _: &App) -> Column {
        let Some(place) = ix.checked_sub(1) else {
            return Column::new("#", "")
                .width(px(76.))
                .p_0()
                .fixed_left()
                .movable(false)
                .selectable(false);
        };
        let shown = self.model.shown[place];
        let column = &self.model.columns[shown.column];
        let result = Column::new(format!("c{}", shown.column), column.info.name.clone())
            .p_0()
            .min_width(px(40.))
            .max_width(px(1200.))
            .width(shown.width);
        let result = match column.info.category {
            TypeCategory::Number => result.text_right(),
            _ => result,
        };
        match place < self.model.frozen {
            true => result.fixed_left(),
            false => result,
        }
    }

    fn render_th(
        &mut self,
        ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        match ix.checked_sub(1) {
            Some(place) => self.header(place, cx).into_any_element(),
            None => div()
                .id("grid-corner")
                .size_full()
                .on_click(cx.listener(|table, _, _, cx| {
                    let grid = table.delegate_mut();
                    grid.selection.select_all();
                    grid.version += 1;
                    cx.notify();
                }))
                .into_any_element(),
        }
    }

    fn render_td(
        &mut self,
        row: usize,
        ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let place = ix.checked_sub(1);
        let (cell, unit) = match place {
            Some(place) => {
                if let Some(editor) = &self.editor {
                    let at = editor.read(cx).place();
                    if Some(at.0) == self.model.row_id(row)
                        && at.1 == self.model.shown[place].column
                    {
                        return editor.clone().into_any_element();
                    }
                }
                (self.cell(row, place, cx), Unit::Cells)
            }
            None => (self.row_number(row, cx), Unit::Rows),
        };
        let column = place.unwrap_or_default();
        cell.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                let grid = table.delegate_mut();
                grid.mouse_down(unit, row, column, event.modifiers, cx);
                if event.click_count == 2 && unit == Unit::Cells {
                    grid.is_dragging = false;
                    let view = grid.view.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = view.update(cx, |view, cx| view.edit_cell(None, window, cx));
                    });
                }
                cx.notify();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |table, _: &MouseDownEvent, _, cx| {
                let grid = table.delegate_mut();
                let is_selected = match unit {
                    Unit::Rows => grid.selection.touches_row(row),
                    _ => grid.selection.contains(row, column),
                };
                if !is_selected {
                    grid.selection.select(unit, row, column);
                    grid.version += 1;
                    cx.notify();
                }
            }),
        )
        .on_mouse_move(cx.listener(move |table, event: &MouseMoveEvent, _, cx| {
            let grid = table.delegate_mut();
            if grid.is_dragging && event.dragging() && grid.selection.head() != Some((row, column))
            {
                grid.selection.extend(row, column);
                grid.version += 1;
                cx.notify();
            }
        }))
        .into_any_element()
    }

    fn cell_label(&self, row: usize, ix: usize, cx: &App) -> Option<SharedString> {
        Some(preview(&self.cell_text(row, ix, cx)).into())
    }

    fn cell_text(&self, row: usize, ix: usize, _: &App) -> String {
        match ix.checked_sub(1) {
            None => (row + 1).to_string(),
            Some(place) => {
                let id = self.model.row_id(row);
                let column = self.model.shown[place].column;
                let text = id.and_then(|id| self.model.cell(id, column).text());
                text.unwrap_or_default().to_owned()
            }
        }
    }

    fn context_menu(
        &mut self,
        _: usize,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        match self.view.upgrade() {
            Some(view) => super::menus::cells(&view, self, menu, window, cx),
            None => menu,
        }
    }

    fn move_column(
        &mut self,
        from: usize,
        to: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        if let (Some(from), Some(to)) = (from.checked_sub(1), to.checked_sub(1)) {
            self.model.move_column(from, to);
            self.selection.clear();
            self.version += 1;
        }
    }

    fn fit_column(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        let place = ix.checked_sub(1)?;
        Some(self.fitting_width(place, window, cx))
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let nothing = |why: &'static str| ui::empty(Scene::Dive, "No rows", why);
        if self.message.is_empty() && self.model.is_filtered() {
            return nothing("No loaded row meets the filter.").into_any_element();
        }
        if self.message.is_empty() && !self.model.shown.is_empty() {
            return nothing("").into_any_element();
        }
        div()
            .size_full()
            .p(size(16.))
            .body()
            .text_color(cx.look().quiet)
            .child(self.message.clone())
            .into_any_element()
    }

    fn has_more(&self, _: &App) -> bool {
        self.more.is_some()
    }

    fn load_more_threshold(&self) -> usize {
        2_000
    }

    fn load_more(&mut self, _: &mut Window, _: &mut Context<TableState<Self>>) {
        self.fetch_more();
    }
}

impl ResultGrid {
    /// The width that shows the name and the values around the current row in
    /// full, as far as that is sensible.
    pub fn fitting_width(&self, place: usize, window: &mut Window, cx: &App) -> Pixels {
        let column = self.model.shown[place].column;
        let theme = cx.theme();
        let size = window.rem_size() * 0.875;
        let measure = |text: String| {
            let run = TextRun {
                len: text.len(),
                font: font(theme.font_family.clone()),
                color: theme.foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window
                .text_system()
                .shape_line(text.into(), size, &[run], None);
            line.width()
        };
        let mut widest = measure(preview(&self.model.columns[column].info.name)) + px(36.);
        let around = self.selection.head().map_or(0, |(row, _)| row);
        let first = around.saturating_sub(FITTED_ROWS / 2);
        // The longest texts are measured, not all of them.
        let mut texts: Vec<String> = (first..(first + FITTED_ROWS).min(self.model.rows()))
            .filter_map(|row| {
                let text = self.model.cell(self.model.row_id(row)?, column).text()?;
                Some(preview(text))
            })
            .collect();
        texts.sort_by_key(|text| std::cmp::Reverse(text.chars().count()));
        for text in texts.into_iter().take(12) {
            widest = widest.max(measure(text));
        }
        // Room for the space at both sides and the border.
        (widest + px(20.)).min(px(700.))
    }
}

#[cfg(test)]
mod tests {
    use super::preview;

    #[test]
    fn previews_are_one_short_line() {
        assert_eq!(preview("a\nb\tc"), "a b c");
        assert_eq!(preview(&"🦦".repeat(200)), "🦦".repeat(200));
        assert_eq!(preview(&"🦦".repeat(201)), format!("{}…", "🦦".repeat(200)));
    }
}
