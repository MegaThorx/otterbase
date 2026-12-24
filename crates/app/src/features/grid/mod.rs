//! The commands for the rows on the screen, wherever they come from. What they
//! do is in [`ui::grid`](crate::ui::grid).

use gpui_kit::{App, Context, Window};
use otterbase_core::data::NewValue;

use crate::{
    registry::{Command, FixedKeys, Menu, Place, Registry, Side, StatusItem},
    ui::grid::{self, COPY_NAMES, CopyAs, GRID, GridView, KEYS, ROWS},
};

const IN_ROWS: Place = Place::new("In rows", has_grid);
const IN_EDITABLE_ROWS: Place = Place::new("In rows that can be changed", is_editable);
const WITH_CHANGES: Place = Place::new("With changed rows", has_changes);

pub fn register(registry: &mut Registry) {
    registry.status(StatusItem {
        id: "rows",
        side: Side::Right,
        render: |_, cx| grid::current(cx)?.read(cx).place(cx),
    });
    for &(title, keys) in KEYS {
        registry.fixed_keys(FixedKeys {
            title,
            keys,
            context: ROWS,
        });
    }
    let mut add = |command: Command, group, shortcut: &'static str, context| {
        // An empty group leaves the menu to the entries used most.
        let command = match group {
            "" => command,
            _ => command.menu(Menu::Data, group),
        };
        registry.command(match shortcut {
            "" => command,
            _ => command.shortcut(shortcut).context(context),
        });
    };

    add(
        Command::new("grid.save", "Save changes", |window, cx| {
            act(window, cx, GridView::save);
        })
        .place(WITH_CHANGES),
        "1 save",
        "secondary-s",
        GRID,
    );
    add(
        Command::new("grid.preview", "Preview changes as SQL", |window, cx| {
            act(window, cx, GridView::preview_changes);
        })
        .place(WITH_CHANGES),
        "1 save",
        "secondary-shift-s",
        GRID,
    );
    add(
        Command::new("grid.discard", "Discard changes", |window, cx| {
            act(window, cx, |view, _, cx| view.discard(cx));
        })
        .place(WITH_CHANGES),
        "1 save",
        "",
        GRID,
    );

    add(
        Command::new("grid.undo", "Undo change of rows", |window, cx| {
            act(window, cx, |view, _, cx| view.undo(cx));
        })
        .place(IN_ROWS),
        "2 undo",
        "secondary-z",
        ROWS,
    );
    add(
        Command::new("grid.redo", "Redo change of rows", |window, cx| {
            act(window, cx, |view, _, cx| view.redo(cx));
        })
        .place(IN_ROWS),
        "2 undo",
        "secondary-shift-z",
        ROWS,
    );

    add(
        Command::new("grid.copy", "Copy cells", |window, cx| {
            act(window, cx, GridView::copy);
        })
        .place(IN_ROWS),
        "3 copy",
        "secondary-c",
        ROWS,
    );
    add(
        Command::new(
            "grid.copy_with_names",
            "Copy cells with column names",
            |window, cx| {
                act(window, cx, |view, window, cx| {
                    view.copy_as(CopyAs::Tsv, true, window, cx);
                });
            },
        )
        .place(IN_ROWS),
        "3 copy",
        "secondary-shift-c",
        ROWS,
    );
    macro_rules! copy_as {
        ($($id:literal, $title:literal, $how:ident;)*) => {$(
            add(
                Command::new($id, $title, |window, cx| {
                    act(window, cx, |view, window, cx| {
                        view.copy_as(CopyAs::$how, COPY_NAMES.get(cx), window, cx);
                    });
                })
                .place(IN_ROWS),
                "",
                "",
                ROWS,
            );
        )*};
    }
    copy_as! {
        "grid.copy_csv", "Copy as CSV", Csv;
        "grid.copy_json", "Copy as JSON", Json;
        "grid.copy_markdown", "Copy as Markdown table", Markdown;
        "grid.copy_insert", "Copy as SQL INSERT", Insert;
        "grid.copy_update", "Copy as SQL UPDATE", Update;
        "grid.copy_in", "Copy as SQL IN list", InList;
    }

    add(
        Command::new("grid.edit", "Edit cell", |window, cx| {
            act(window, cx, |view, window, cx| {
                view.edit_cell(None, window, cx)
            });
        })
        .place(IN_ROWS),
        "5 edit",
        "f2",
        ROWS,
    );
    add(
        Command::new("grid.paste", "Paste cells", |window, cx| {
            act(window, cx, |view, window, cx| view.paste(false, window, cx));
        })
        .place(IN_ROWS),
        "5 edit",
        "secondary-v",
        ROWS,
    );
    add(
        Command::new("grid.paste_rows", "Paste as new rows", |window, cx| {
            act(window, cx, |view, window, cx| view.paste(true, window, cx));
        })
        .place(IN_EDITABLE_ROWS),
        "5 edit",
        "secondary-shift-v",
        ROWS,
    );
    add(
        Command::new("grid.set_null", "Set to NULL", |window, cx| {
            act(window, cx, |view, _, cx| view.fill(NewValue::Null, cx));
        })
        .place(IN_EDITABLE_ROWS),
        "5 edit",
        "secondary-alt-n",
        ROWS,
    );
    add(
        Command::new("grid.set_default", "Set to default", |window, cx| {
            act(window, cx, |view, _, cx| view.fill(NewValue::Default, cx));
        })
        .place(IN_EDITABLE_ROWS),
        "5 edit",
        "secondary-alt-d",
        ROWS,
    );
    add(
        Command::new("grid.clear", "Clear cells or delete rows", |window, cx| {
            act(window, cx, |view, _, cx| view.clear_selected(cx));
        })
        .place(IN_ROWS),
        "5 edit",
        "delete",
        ROWS,
    );

    add(
        Command::new("grid.add_row", "Add row", |window, cx| {
            act(window, cx, GridView::add_row);
        })
        .place(IN_EDITABLE_ROWS),
        "6 rows",
        "alt-insert",
        ROWS,
    );
    add(
        Command::new("grid.duplicate_rows", "Duplicate rows", |window, cx| {
            act(window, cx, GridView::duplicate_rows);
        })
        .place(IN_EDITABLE_ROWS),
        "6 rows",
        "secondary-d",
        ROWS,
    );
    add(
        Command::new("grid.delete_rows", "Delete rows", |window, cx| {
            act(window, cx, |view, _, cx| view.delete_rows(cx));
        })
        .place(IN_EDITABLE_ROWS),
        "6 rows",
        "secondary-delete",
        ROWS,
    );

    add(
        Command::new("grid.filter", "Filter", |window, cx| {
            act(window, cx, GridView::toggle_filter);
        })
        .place(IN_ROWS),
        "7 look",
        "secondary-f",
        ROWS,
    );
    add(
        Command::new(
            "grid.filter_value",
            "Filter by value of cell",
            |window, cx| {
                act(window, cx, |view, window, cx| {
                    view.filter_by_value(otterbase_core::data::Operator::Is, window, cx);
                });
            },
        )
        .place(IN_ROWS),
        "7 look",
        "secondary-shift-f",
        ROWS,
    );
    add(
        Command::new("grid.group", "Group and count", |window, cx| {
            act(window, cx, |view, window, cx| {
                view.group_by(None, window, cx)
            });
        })
        .place(IN_ROWS),
        "7 look",
        "secondary-shift-g",
        ROWS,
    );
    add(
        Command::new("grid.follow", "Go to referenced row", |window, cx| {
            act(window, cx, |view, _, cx| view.follow_reference(cx));
        })
        .place(IN_ROWS),
        "7 look",
        "f4",
        ROWS,
    );
    add(
        Command::new("grid.go_to_row", "Go to row…", |window, cx| {
            act(window, cx, GridView::ask_for_row);
        })
        .place(IN_ROWS),
        "7 look",
        "secondary-g",
        ROWS,
    );
    add(
        Command::new("grid.load_all", "Load all rows", |window, cx| {
            act(window, cx, |view, _, cx| view.load_all(cx));
        })
        .place(IN_ROWS),
        "7 look",
        "",
        ROWS,
    );

    add(
        Command::new("grid.panel", "Show value and row", |window, cx| {
            act(window, cx, GridView::toggle_panel);
        })
        .place(IN_ROWS),
        "8 view",
        "f3",
        GRID,
    );
    add(
        Command::new("grid.fit", "Fit all columns", |window, cx| {
            act(window, cx, |view, window, cx| {
                view.fit_columns(None, window, cx)
            });
        })
        .place(IN_ROWS),
        "8 view",
        "",
        ROWS,
    );
    add(
        Command::new(
            "grid.hide_columns",
            "Hide selected columns",
            |window, cx| {
                act(window, cx, |view, _, cx| view.hide_selected(cx));
            },
        )
        .place(IN_ROWS),
        "8 view",
        "",
        ROWS,
    );
    add(
        Command::new("grid.show_columns", "Show all columns", |window, cx| {
            act(window, cx, |view, _, cx| view.show_all_columns(cx));
        })
        .place(IN_ROWS),
        "8 view",
        "",
        ROWS,
    );
}

fn act(
    window: &mut Window,
    cx: &mut App,
    act: impl FnOnce(&mut GridView, &mut Window, &mut Context<GridView>) + 'static,
) {
    if let Some(view) = grid::current(cx) {
        view.update(cx, |view, cx| view.settle(window, cx, act));
    }
}

fn has_grid(cx: &App) -> bool {
    grid::current(cx).is_some()
}

fn is_editable(cx: &App) -> bool {
    grid::current(cx).is_some_and(|view| view.read(cx).is_editable(cx))
}

fn has_changes(cx: &App) -> bool {
    grid::current(cx).is_some_and(|view| view.read(cx).may_save(cx))
}
