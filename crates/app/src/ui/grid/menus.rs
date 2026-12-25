//! The bar above the rows and the menus on the right mouse button.

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Icon, h_flex,
        menu::{PopupMenu, PopupMenuItem},
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::ObjectName,
    data::{Condition, Filter, Operator},
};

use super::{GridEvent, GridView, ResultGrid, edits::RowId, selection::Unit};
use crate::{
    registry::{RunCommand, commands},
    ui::{self, ActiveLook as _, Letters as _, menus::Entry, size},
};

type Act = fn(&mut GridView, &mut Window, &mut Context<GridView>);

fn item(title: impl Into<SharedString>, view: &Entity<GridView>, act: Act) -> PopupMenuItem {
    let view = view.downgrade();
    PopupMenuItem::new(title).on_click(move |_, window, cx| {
        let _ = view.update(cx, |view, cx| act(view, window, cx));
    })
}

/// An entry that also shows the shortcut of its command.
fn command(title: &'static str, id: &'static str) -> PopupMenuItem {
    PopupMenuItem::new(title).action(Box::new(RunCommand { id }))
}

/// Where a foreign key leads from a row, in words, with what finds the rows
/// there.
pub(super) fn references(
    view: &GridView,
    grid: &ResultGrid,
    cx: &App,
) -> Vec<(String, ObjectName, Filter)> {
    let row = grid.selection.head().map(|(row, _)| row);
    let (Some(source), Some(row)) = (&view.source, row.and_then(|row| grid.model.row_id(row)))
    else {
        return Vec::new();
    };
    let filter = |here: &[String], there: &[String]| -> Option<Filter> {
        let conditions = here.iter().zip(there).map(|(here, there)| {
            // Without a value there is nothing to go to.
            let value = grid.model.cell(row, source.place(here)?).text()?;
            Some(Condition::cell(there.clone(), Some(value)))
        });
        Some(Filter {
            conditions: conditions.collect::<Option<_>>()?,
            ..Filter::default()
        })
    };
    let details = source.relations(cx);
    let mut found = Vec::new();
    for key in &details.relation.foreign_keys {
        if let Some(filter) = filter(&key.columns, &key.referenced_columns) {
            let title = format!("Go to {} ({})", key.references.name, key.columns.join(", "));
            found.push((title, key.references.clone(), filter));
        }
    }
    for reference in &details.referenced_by {
        let key = &reference.key;
        if let Some(filter) = filter(&key.referenced_columns, &key.columns) {
            let title = format!(
                "Show {} that refer to this row ({})",
                reference.table.name,
                key.columns.join(", ")
            );
            found.push((title, reference.table.clone(), filter));
        }
    }
    found
}

/// The menu on the rows. The table is in use while it is built, hence `grid`.
pub fn cells(
    view: &Entity<GridView>,
    grid: &ResultGrid,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut App,
) -> PopupMenu {
    let this = view.read(cx);
    if this.is_group {
        return menu
            .item(item("Show these rows", view, |view, _, cx| {
                view.drill_down(cx);
            }))
            .item(command("Copy", "grid.copy"));
    }
    let model = &grid.model;
    let row = grid.selection.head().and_then(|(row, _)| model.row_id(row));
    let is_fixed = this.why_fixed(cx).is_some();
    let is_changed = row.is_some_and(|row| {
        matches!(row, RowId::New(_))
            || model.edits.is_deleted(row)
            || (0..model.columns.len()).any(|column| model.is_changed(row, column))
    });
    let references = references(this, grid, cx);
    let weak = view.downgrade();
    let command = |id, title: &'static str, group| {
        Entry::command(id, group, cx).map(|entry| entry.title(title))
    };
    let act = |title: String, group, act: Act| {
        let view = weak.clone();
        Entry::new(title, group, move |window, cx| {
            let _ = view.update(cx, |view, cx| act(view, window, cx));
        })
    };
    let mut entries: Vec<Entry> = command("grid.copy", "Copy", "copy").into_iter().collect();
    // The value of the current cell, to filter by.
    let value = grid
        .selection
        .head()
        .filter(|_| grid.selection.unit() == Unit::Cells)
        .and_then(|(row, place)| {
            let column = model.shown.get(place)?.column;
            let cell = model.cell(model.row_id(row)?, column);
            let value = cell.text().map(super::delegate::preview);
            let short = value.map_or("NULL".to_owned(), |value| {
                let mut short: String = value.chars().take(24).collect();
                if short.len() < value.len() {
                    short.push('…');
                }
                format!("“{short}”")
            });
            Some((model.columns[column].info.name.clone(), short))
        });
    let copies = weak.clone();
    entries.push(Entry::list("Copy as", "copy", move |menu, _, cx| {
        GridView::copy_menu(copies.clone(), menu, cx)
    }));
    if !is_fixed {
        entries.extend(command("grid.paste", "Paste", "copy"));
    }
    if let Some((name, value)) = value {
        let filter = |title, operator| {
            let view = weak.clone();
            let entry = Entry::new(title, "find", move |window, cx| {
                let _ = view.update(cx, |view, cx| view.filter_by_value(operator, window, cx));
            });
            entry.in_list("Filter by this value")
        };
        let only = format!("Only rows where {name} is {value}");
        let without = format!("Without rows where {name} is {value}");
        entries.push(filter(only, Operator::Is));
        entries.push(filter(without, Operator::IsNot));
    }
    for (title, table, filter) in references {
        let view = weak.clone();
        let entry = Entry::new(title, "find", move |_, cx| {
            let (table, filter) = (table.clone(), filter.clone());
            let _ = view.update(cx, |_, cx| cx.emit(GridEvent::Follow { table, filter }));
        });
        entries.push(entry.in_list("Rows in other tables"));
    }
    if !is_fixed {
        entries.extend(command("grid.edit", "Edit", "edit"));
        let values = [
            command("grid.set_null", "Set to NULL", "edit"),
            command("grid.set_default", "Set to default", "edit"),
        ];
        let values = values.into_iter().flatten();
        entries.extend(values.map(|entry| entry.in_list("Set to")));
        if is_changed {
            entries.push(act(
                "Take back changes of these rows".into(),
                "edit",
                |view, _, cx| view.revert_rows(cx),
            ));
        }
        entries.extend(command("grid.add_row", "Add row", "rows"));
        entries.extend(command("grid.duplicate_rows", "Duplicate rows", "rows"));
        entries.extend(command("grid.delete_rows", "Delete rows", "rows").map(Entry::danger));
    }
    entries.extend(command("grid.panel", "Show value and row", "panel"));
    ui::menus::fill(menu.max_w(px(420.)), entries, window, cx)
}

/// The menu on the name of a column.
pub fn column(
    view: &Entity<GridView>,
    column: usize,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    type Act = fn(&mut GridView, usize, &mut Window, &mut Context<GridView>);
    let this = view.read(cx);
    let model = this.model(cx);
    let place = this.place_of(column, cx).unwrap_or_default();
    let is_frozen = place < model.frozen;
    let has_hidden = !model.hidden().is_empty();
    let is_last = model.shown.len() == 1;
    let sort = &this.grid(cx).sort;
    let sorted = sort.iter().find(|(other, _)| *other == column);
    let sorted = sorted.map(|(_, descending)| *descending);
    let by_others = sort.iter().any(|(other, _)| *other != column);
    let has_sort = !sort.is_empty();
    let name = model.columns[column].info.name.clone();
    let is_group = this.is_group;
    let entry = |title: &'static str, group: &'static str, act: Act| {
        let view = view.downgrade();
        Entry::new(title, group, move |window, cx| {
            let _ = view.update(cx, |view, cx| act(view, column, window, cx));
        })
    };
    let mut entries = vec![
        entry("Sort ascending", "sort", |view, column, window, cx| {
            view.sort_by(column, Some(false), false, window, cx);
        })
        .checked(sorted == Some(false)),
        entry("Sort descending", "sort", |view, column, window, cx| {
            view.sort_by(column, Some(true), false, window, cx);
        })
        .checked(sorted == Some(true)),
    ];
    if has_sort {
        entries.push(entry("Don't sort", "sort", |view, _, window, cx| {
            view.clear_sort(window, cx);
        }));
    }
    if by_others {
        let up: Act = |view, column, window, cx| {
            view.sort_by(column, Some(false), true, window, cx);
        };
        let down: Act = |view, column, window, cx| {
            view.sort_by(column, Some(true), true, window, cx);
        };
        entries.push(entry("Then sort ascending", "sort", up).in_list("Then sort"));
        entries.push(entry("Then sort descending", "sort", down).in_list("Then sort"));
    }
    if !is_group {
        entries.push(entry("Filter…", "rows", |view, column, window, cx| {
            view.add_condition(column, window, cx);
        }));
        let group: Act = |view, column, window, cx| view.group_by(Some(column), window, cx);
        entries.push(entry("Group by this column", "rows", group));
    }
    let fits: [(&str, Act); 2] = [
        ("Fit to values", |view, column, window, cx| {
            view.fit_columns(Some(column), window, cx);
        }),
        ("Fit all columns", |view, _, window, cx| {
            view.fit_columns(None, window, cx);
        }),
    ];
    let fits = fits.map(|(title, act)| entry(title, "column", act).in_list("Width"));
    entries.extend(fits);
    let freeze: Act = |view, column, _, cx| view.toggle_frozen(column, cx);
    entries.push(entry("Keep in place", "column", freeze).checked(is_frozen));
    if !is_last {
        let hide: Act = |view, column, _, cx| view.hide_column(column, cx);
        entries.push(entry("Hide", "column", hide));
    }
    if has_hidden {
        let show: Act = |view, _, _, cx| view.show_all_columns(cx);
        entries.push(entry("Show all columns", "column", show));
    }
    entries.push(Entry::new("Copy name", "copy", move |_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
    }));
    ui::menus::fill(menu, entries, window, cx)
}

impl GridView {
    /// How it all is, for the start of a bar: how many rows there are, or what
    /// is being done.
    pub fn note(&self, cx: &App) -> impl IntoElement + use<> {
        let look = cx.look();
        let is_failure = self.is_failure && self.work.is_none();
        let status = match &self.work {
            Some((work, _)) => work.clone(),
            None => self.status.clone(),
        };
        h_flex()
            .id("result-status")
            .min_w_0()
            .gap(size(10.))
            .body()
            .text_color(look.quiet)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(is_failure, |line| line.text_color(look.danger))
                    .child(status),
            )
            .children(
                self.arranged_text(cx)
                    .map(|text| div().flex_shrink_0().child(text)),
            )
    }

    /// What can be done with the rows, for the end of a bar. `more` is what
    /// the page adds behind the “…”.
    pub fn tools(
        &self,
        more: impl Fn(&App) -> Vec<Entry> + 'static,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let has_rows = !self.model(cx).columns.is_empty() && self.grid(cx).message().is_empty();
        if self.groups.is_some() || !has_rows {
            return Vec::new();
        }
        let look = *cx.look();
        let is_grouped = self.is_group;
        let mut tools = Vec::new();
        if let Some(why) = self.why_fixed(cx).filter(|_| !is_grouped) {
            let lock = h_flex()
                .id("grid-read-only")
                .role(Role::Image)
                .aria_label(format!("These rows can't be changed. {why}"))
                .size(size(30.))
                .flex_shrink_0()
                .justify_center()
                .child(
                    Icon::new(IconName::Lock)
                        .size(size(14.))
                        .text_color(look.quiet),
                )
                .tooltip(move |window, cx| Tooltip::new(why.clone()).build(window, cx));
            tools.push(lock.into_any_element());
        }
        if !is_grouped {
            let has_filter = self.filter_bar.is_some();
            tools.push(
                ui::ghost_button("grid-filter", "Filter")
                    .icon(match self.filter.is_empty() {
                        true => IconName::ListFilter,
                        false => IconName::FunnelPlus,
                    })
                    .tooltip(commands::with_shortcut("Filter", "grid.filter", cx))
                    .toggled(has_filter)
                    .when(has_filter, |button| button.bg(look.raised))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_filter(window, cx)))
                    .into_any_element(),
            );
            tools.push(
                ui::ghost_button("grid-export", "Export")
                    .icon(IconName::Download)
                    .tooltip(commands::with_shortcut("Export", "transfer.export", cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        // It looks for the current rows.
                        this.become_current(cx);
                        window.defer(cx, |window, cx| {
                            commands::run("transfer.export", window, cx);
                        });
                    }))
                    .into_any_element(),
            );
        }
        let view = cx.weak_entity();
        tools.push(ui::menus::more_button(
            "grid-more",
            move |_, cx| {
                // The commands look for the current rows.
                let _ = view.update(cx, |view, cx| view.become_current(cx));
                let mut entries = more_entries(&view, is_grouped, cx);
                entries.extend(more(cx));
                entries
            },
            cx,
        ));
        if !is_grouped {
            tools.push(
                ui::icon_toggle(
                    "grid-panel",
                    IconName::PanelRight,
                    "Show value and row",
                    self.has_panel,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_panel(window, cx)))
                .into_any_element(),
            );
        }
        tools
    }

    /// The bar for places that don't have one of their own.
    pub(super) fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        ui::bar()
            .id("grid-toolbar")
            .min_h(size(42.))
            .child(self.note(cx))
            .child(ui::gap())
            .children(self.tools(|_| Vec::new(), cx))
    }

    /// Below the rows as long as there is something to save.
    pub(super) fn changes_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let edits = &self.model(cx).edits;
        let count = edits.count();
        if count == 0 {
            return None;
        }
        let look = *cx.look();
        let is_working = self.work.is_some();
        let (new, deleted) = (edits.new_rows().len(), edits.deleted().count());
        let changed = count.saturating_sub(new + deleted);
        let parts = [(changed, "changed"), (deleted, "deleted"), (new, "new")];
        let parts = parts.into_iter().filter(|(count, _)| *count > 0);
        let parts: Vec<_> = parts
            .map(|(count, what)| format!("{} {what}", ui::grouped(count)))
            .collect();
        Some(
            h_flex()
                .id("grid-changes")
                .flex_shrink_0()
                .h(size(52.))
                .px(size(14.))
                .gap(size(8.))
                .bg(look.raised)
                .child(div().size(size(8.)).rounded_full().bg(look.key))
                .child(
                    div()
                        .flex_shrink_0()
                        .title_font()
                        .body()
                        .child(match count {
                            1 => "1 change is not saved".to_owned(),
                            _ => format!("{} changes are not saved", ui::grouped(count)),
                        }),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .body()
                        .text_color(look.quiet)
                        .child(parts.join(", ")),
                )
                .child(ui::gap())
                .child(
                    ui::ghost_button("grid-preview", "Preview as SQL")
                        .disabled(is_working)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.preview_changes(window, cx)),
                        ),
                )
                .child(
                    ui::ghost_button("grid-discard", "Discard")
                        .disabled(is_working)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.discard(cx);
                            this.set_status("The changes were discarded.", false, cx);
                        })),
                )
                .child(
                    ui::primary_button("grid-save", "Save changes")
                        .loading(is_working)
                        .tooltip(commands::with_shortcut(
                            "Write the changes to the database",
                            "grid.save",
                            cx,
                        ))
                        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
        )
    }
}

fn more_entries(view: &WeakEntity<GridView>, is_grouped: bool, cx: &App) -> Vec<Entry> {
    let Some(this) = view.upgrade() else {
        return Vec::new();
    };
    let (columns, copies) = (view.clone(), view.clone());
    let edits = &this.read(cx).model(cx).edits;
    let (can_undo, can_redo) = (edits.can_undo(), edits.can_redo());
    let command = |id, group| Entry::command(id, group, cx);
    let show = [
        command("chart.open", "show"),
        command("map.open", "show"),
        Some(Entry::list("Columns", "show", move |menu, _, cx| {
            columns_menu(&columns, menu, cx)
        })),
        Some(Entry::list("Copy as", "show", move |menu, _, cx| {
            GridView::copy_menu(copies.clone(), menu, cx)
        })),
    ];
    let mut entries: Vec<_> = show.into_iter().flatten().collect();
    if !is_grouped {
        entries.extend(command("grid.go_to_row", "rows"));
        entries.extend(command("grid.group", "rows"));
        if this.read(cx).grid(cx).is_waiting_for_more() {
            entries.extend(command("grid.load_all", "rows"));
        }
        let rows = [
            command("grid.add_row", "edit"),
            command("grid.duplicate_rows", "edit"),
            command("grid.delete_rows", "edit").map(Entry::danger),
        ];
        let rows = rows.into_iter().flatten();
        entries.extend(rows.map(|entry| entry.in_list("Change rows")));
        let others = [
            command("grid.undo", "undo").filter(|_| can_undo),
            command("grid.redo", "undo").filter(|_| can_redo),
        ];
        entries.extend(others.into_iter().flatten());
    }
    entries
}

/// Every column with a check mark if it is shown.
fn columns_menu(view: &WeakEntity<GridView>, menu: PopupMenu, cx: &App) -> PopupMenu {
    let Some(this) = view.upgrade() else {
        return menu;
    };
    let model = this.read(cx).model(cx);
    let hidden = model.hidden();
    let all = view.clone();
    let mut menu = menu
        .item(
            PopupMenuItem::new("Show all columns")
                .disabled(hidden.is_empty())
                .on_click(move |_, _, cx| {
                    let _ = all.update(cx, |view, cx| view.show_all_columns(cx));
                }),
        )
        .item({
            let view = view.clone();
            PopupMenuItem::new("Fit all columns").on_click(move |_, window, cx| {
                let _ = view.update(cx, |view, cx| view.fit_columns(None, window, cx));
            })
        })
        .separator();
    for (column, known) in model.columns.iter().enumerate() {
        let is_shown = !hidden.contains(&column);
        let view = view.clone();
        menu = menu.item(
            PopupMenuItem::new(known.key.clone())
                .checked(is_shown)
                .on_click(move |_, _, cx| {
                    let _ = view.update(cx, |view, cx| match is_shown {
                        true => view.hide_column(column, cx),
                        false => view.show_column(column, cx),
                    });
                }),
        );
    }
    menu
}
