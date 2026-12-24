//! The bar above the rows and the menus on the right mouse button.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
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
    ui,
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
    // Otherwise a long menu hides its end, even with room left.
    let menu = menu.max_h(window.viewport_size().height - px(40.));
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
    let mut menu = menu
        .max_w(px(420.))
        .item(command("Copy", "grid.copy"))
        .item(command("Copy with column names", "grid.copy_with_names"));
    let copies = weak.clone();
    let formats = PopupMenu::build(window, cx, move |menu, _, cx| {
        GridView::copy_menu(copies, menu, cx)
    });
    menu = menu.item(PopupMenuItem::submenu("Copy as", formats));
    menu = menu
        .separator()
        .item(command("Edit", "grid.edit").disabled(is_fixed))
        .item(command("Paste", "grid.paste").disabled(is_fixed))
        .item(command("Set to NULL", "grid.set_null").disabled(is_fixed))
        .item(command("Set to default", "grid.set_default").disabled(is_fixed))
        .separator()
        .item(command("Add row", "grid.add_row").disabled(is_fixed))
        .item(command("Duplicate rows", "grid.duplicate_rows").disabled(is_fixed))
        .item(command("Delete rows", "grid.delete_rows").disabled(is_fixed));
    if is_changed {
        menu = menu.item(item(
            "Take back changes of these rows",
            view,
            |view, _, cx| {
                view.revert_rows(cx);
            },
        ));
    }
    if !references.is_empty() {
        menu = menu.separator();
        for (title, table, filter) in references {
            let view = weak.clone();
            menu = menu.item(PopupMenuItem::new(title).on_click(move |_, _, cx| {
                let (table, filter) = (table.clone(), filter.clone());
                let _ = view.update(cx, |_, cx| cx.emit(GridEvent::Follow { table, filter }));
            }));
        }
    }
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
    if let Some((name, value)) = value {
        menu = menu
            .separator()
            .item(item(
                format!("Only rows where {name} is {value}"),
                view,
                |view, window, cx| view.filter_by_value(Operator::Is, window, cx),
            ))
            .item(item(
                format!("Without rows where {name} is {value}"),
                view,
                |view, window, cx| view.filter_by_value(Operator::IsNot, window, cx),
            ));
    }
    menu.separator()
        .item(command("Show value and row", "grid.panel"))
}

/// The menu on the name of a column.
pub fn column(
    view: &Entity<GridView>,
    column: usize,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let _ = window;
    let this = view.read(cx);
    let model = this.model(cx);
    let place = this.place_of(column, cx).unwrap_or_default();
    let is_frozen = place < model.frozen;
    let has_hidden = !model.hidden().is_empty();
    let is_last = model.shown.len() == 1;
    let sorted = this
        .grid(cx)
        .sort
        .iter()
        .find(|(other, _)| *other == column)
        .map(|(_, descending)| *descending);
    let has_sort = !this.grid(cx).sort.is_empty();
    let name = SharedString::from(model.columns[column].info.name.clone());
    let is_group = this.is_group;
    let act = |title: &str, act: fn(&mut GridView, usize, &mut Window, &mut Context<GridView>)| {
        let view = view.downgrade();
        PopupMenuItem::new(title.to_owned()).on_click(move |_, window, cx| {
            let _ = view.update(cx, |view, cx| act(view, column, window, cx));
        })
    };
    let mut menu = menu
        .item(
            act("Sort ascending", |view, column, window, cx| {
                view.sort_by(column, Some(false), false, window, cx);
            })
            .checked(sorted == Some(false)),
        )
        .item(
            act("Sort descending", |view, column, window, cx| {
                view.sort_by(column, Some(true), false, window, cx);
            })
            .checked(sorted == Some(true)),
        );
    if has_sort {
        menu = menu
            .item(act("Then sort ascending", |view, column, window, cx| {
                view.sort_by(column, Some(false), true, window, cx);
            }))
            .item(act("Then sort descending", |view, column, window, cx| {
                view.sort_by(column, Some(true), true, window, cx);
            }))
            .item(act("Don't sort", |view, _, window, cx| {
                view.clear_sort(window, cx);
            }));
    }
    if !is_group {
        menu = menu
            .separator()
            .item(act("Filter…", |view, column, window, cx| {
                view.add_condition(column, window, cx);
            }))
            .item(act("Group by this column", |view, column, window, cx| {
                view.group_by(Some(column), window, cx);
            }));
    }
    menu = menu
        .separator()
        .item(act("Fit to values", |view, column, window, cx| {
            view.fit_columns(Some(column), window, cx);
        }))
        .item(act("Fit all columns", |view, _, window, cx| {
            view.fit_columns(None, window, cx);
        }))
        .item(
            act("Keep in place", |view, column, _, cx| {
                view.toggle_frozen(column, cx);
            })
            .checked(is_frozen),
        )
        .item(act("Hide", |view, column, _, cx| view.hide_column(column, cx)).disabled(is_last));
    if has_hidden {
        menu = menu.item(act("Show all columns", |view, _, _, cx| {
            view.show_all_columns(cx);
        }));
    }
    let copied = name.to_string();
    menu.separator()
        .item(PopupMenuItem::new("Copy name").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
        }))
}

impl GridView {
    pub(super) fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let fixed = self.why_fixed(cx);
        let is_fixed = fixed.is_some();
        let edits = &self.model(cx).edits;
        let count = edits.count();
        let (can_undo, can_redo) = (edits.can_undo(), edits.can_redo());
        let is_working = self.work.is_some();
        let theme = cx.theme();
        let button = |id: &'static str, icon: IconName, tip: &'static str, act: Act| {
            Button::new(id)
                .icon(icon)
                .small()
                .ghost()
                .tooltip(tip)
                .accessibility_label(tip)
                .on_click(cx.listener(move |this, _, window, cx| act(this, window, cx)))
        };
        let view = cx.weak_entity();
        let copies = view.clone();
        let changes = h_flex()
            .gap_0p5()
            .child(
                button("grid-add", IconName::Plus, "Add row", GridView::add_row)
                    .disabled(is_fixed || is_working),
            )
            .child(
                button(
                    "grid-duplicate",
                    IconName::CopyPlus,
                    "Duplicate rows",
                    GridView::duplicate_rows,
                )
                .disabled(is_fixed || is_working),
            )
            .child(
                button(
                    "grid-delete",
                    IconName::Minus,
                    "Delete rows",
                    |this, _, cx| {
                        this.delete_rows(cx);
                    },
                )
                .disabled(is_fixed || is_working),
            )
            .child(
                button("grid-undo", IconName::Undo2, "Undo", |this, _, cx| {
                    this.undo(cx);
                })
                .disabled(!can_undo || is_working),
            )
            .child(
                button("grid-redo", IconName::Redo2, "Redo", |this, _, cx| {
                    this.redo(cx);
                })
                .disabled(!can_redo || is_working),
            );
        let saving = h_flex()
            .gap_1()
            .child(
                Button::new("grid-save")
                    .label("Save")
                    .xsmall()
                    .primary()
                    .loading(is_working)
                    .tooltip("Write the changes to the database")
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
            .child(
                Button::new("grid-preview")
                    .label("Preview SQL")
                    .xsmall()
                    .disabled(is_working)
                    .on_click(cx.listener(|this, _, window, cx| this.preview_changes(window, cx))),
            )
            .child(
                Button::new("grid-discard")
                    .label("Discard")
                    .xsmall()
                    .disabled(is_working)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.discard(cx);
                        this.set_status("The changes were discarded.", false, cx);
                    })),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(ui::count(count, "changed row", "changed rows")),
            );
        let read_only = fixed.filter(|_| !self.is_group).map(|why| {
            h_flex()
                .id("grid-read-only")
                .gap_1()
                .min_w_0()
                .text_sm()
                .text_color(theme.muted_foreground)
                .tooltip({
                    let why = why.clone();
                    move |window, cx| Tooltip::new(why.clone()).build(window, cx)
                })
                .child(
                    gpui_kit::component::Icon::new(IconName::Lock)
                        .size_3()
                        .flex_shrink_0(),
                )
                .child(div().min_w_0().truncate().child(why))
        });
        let has_filter = self.filter_bar.is_some();
        let is_grouped = self.is_group;
        let tools = h_flex()
            .gap_0p5()
            .flex_shrink_0()
            .when(!is_grouped, |tools| {
                tools
                    .child(
                        button(
                            "grid-filter",
                            match self.filter.is_empty() {
                                true => IconName::ListFilter,
                                false => IconName::FunnelPlus,
                            },
                            "Filter",
                            GridView::toggle_filter,
                        )
                        .toggled(has_filter),
                    )
                    .child(button(
                        "grid-group",
                        IconName::Group,
                        "Group and count",
                        |this, window, cx| this.group_by(None, window, cx),
                    ))
            })
            .child(button(
                "grid-chart",
                IconName::ChartColumn,
                "Show as chart",
                |this, window, cx| {
                    // It looks for the current grid.
                    this.become_current(cx);
                    window.defer(cx, |window, cx| commands::run("chart.open", window, cx));
                },
            ))
            .child(
                Button::new("grid-columns")
                    .icon(IconName::Columns3Cog)
                    .small()
                    .ghost()
                    .tooltip("Columns")
                    .accessibility_label("Columns")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                        columns_menu(&view, menu, cx)
                    }),
            )
            .when(!is_grouped, |tools| {
                tools.child(
                    Button::new("grid-export")
                        .icon(IconName::Download)
                        .small()
                        .ghost()
                        .tooltip(commands::with_shortcut("Export", "transfer.export", cx))
                        .accessibility_label("Export")
                        .on_click(|_, window, cx| {
                            commands::run("transfer.export", window, cx);
                        }),
                )
            })
            .child(
                Button::new("grid-copy")
                    .icon(IconName::Copy)
                    .small()
                    .ghost()
                    .tooltip("Copy as")
                    .accessibility_label("Copy as")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                        GridView::copy_menu(copies.clone(), menu, cx)
                    }),
            )
            .when(!is_grouped, |tools| {
                tools.child(
                    button(
                        "grid-panel",
                        IconName::PanelRight,
                        "Show value and row",
                        GridView::toggle_panel,
                    )
                    .toggled(self.has_panel),
                )
            });
        h_flex()
            .id("grid-toolbar")
            .flex_shrink_0()
            .h(px(34.))
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .when(!is_grouped, |bar| bar.child(changes))
            .when(count > 0, |bar| bar.child(saving))
            .children(read_only)
            .child(div().flex_1())
            .child(tools)
    }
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
        .scrollable(true)
        .max_h(px(420.))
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
