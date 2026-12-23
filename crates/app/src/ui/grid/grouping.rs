//! Groups of rows with their number and totals, without writing SQL.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    ColumnInfo, RowBatch, TypeCategory,
    data::{Aggregate, Condition, Function, Grouping, TableQuery, group_rows},
};

use super::{GridEvent, GridView, Source, model::Model};
use crate::ui;

/// The place of the rows while they are grouped.
pub struct GroupView {
    parent: WeakEntity<GridView>,
    model: Model,
    source: Option<Source>,
    /// What the groups are made of: the table with its filter, or the loaded
    /// rows.
    query: Option<TableQuery>,
    covers: SharedString,
    grouping: Grouping,
    grid: Entity<GridView>,
    work: Task<()>,
    _events: Subscription,
}

type Grouped = Result<(Vec<ColumnInfo>, Vec<RowBatch>), String>;

/// Groups the rows on the screen.
fn group(model: &Model, grouping: &Grouping) -> Grouped {
    let place = |name: &String| {
        model
            .column_by_key(name)
            .ok_or_else(|| format!("There is no column “{name}”."))
    };
    let by = grouping
        .by
        .iter()
        .map(place)
        .collect::<Result<Vec<_>, _>>()?;
    let mut aggregates = Vec::new();
    for aggregate in &grouping.aggregates {
        aggregates.push((aggregate.function, place(&aggregate.column)?));
    }
    let rows: Vec<_> = (0..model.rows())
        .filter_map(|row| model.row_id(row))
        .filter(|row| !model.edits.is_deleted(*row))
        .collect();
    let categories: Vec<_> = (0..model.columns.len())
        .map(|column| model.category(column))
        .collect();
    let cell = |row: usize, column: usize| model.cell(rows[row], column).text();
    let batch = group_rows(rows.len(), cell, &categories, &by, &aggregates);
    let mut columns: Vec<_> = by
        .iter()
        .map(|column| model.columns[*column].info.clone())
        .collect();
    let number = |name: String| ColumnInfo {
        name,
        category: TypeCategory::Number,
        ..ColumnInfo::default()
    };
    columns.push(number("count".into()));
    for (aggregate, (_, column)) in grouping.aggregates.iter().zip(&aggregates) {
        let category = match aggregate.function {
            Function::Min | Function::Max => model.category(*column),
            _ => TypeCategory::Number,
        };
        columns.push(ColumnInfo {
            category,
            ..number(aggregate.title())
        });
    }
    Ok((columns, vec![batch]))
}

impl GroupView {
    fn run(&mut self, cx: &mut Context<Self>) {
        if self.grouping.by.is_empty() && self.grouping.aggregates.is_empty() {
            self.work = Task::ready(());
            return self.grid.update(cx, |grid, cx| {
                grid.show_message("Choose the columns to group by.", cx);
                grid.set_status("Nothing to group yet", false, cx);
            });
        }
        self.grid
            .update(cx, |grid, cx| grid.set_status("Grouping…", false, cx));
        let (model, grouping) = (self.model.clone(), self.grouping.clone());
        let remote = self.query.clone().zip(self.source.clone());
        self.work = cx.spawn(async move |this, cx| {
            let result: Grouped = match remote {
                Some((query, source)) => {
                    async {
                        let sql = query.group(&grouping, source.dialect)?;
                        let session = source.worker.session().await?;
                        let rows = session.fetch(&sql).await.map_err(|error| error.message)?;
                        let columns = rows.columns().to_vec();
                        Ok((columns, rows.into_batches()))
                    }
                    .await
                }
                None => {
                    cx.background_spawn(async move { group(&model, &grouping) })
                        .await
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.grid.update(cx, |grid, cx| match result {
                    Ok((columns, batches)) => {
                        grid.start(&columns, None, cx);
                        let count = batches.iter().map(RowBatch::rows).sum();
                        grid.change_model(cx, |model| {
                            batches.into_iter().for_each(|batch| model.push(batch));
                        });
                        grid.set_status(ui::count(count, "group", "groups"), false, cx);
                    }
                    Err(message) => {
                        grid.show_message(&message, cx);
                        grid.set_status("Grouping failed", true, cx);
                    }
                });
            });
        });
        cx.notify();
    }

    #[cfg(test)]
    pub fn grid(&self) -> Entity<GridView> {
        self.grid.clone()
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Grouping)) {
        change(&mut self.grouping);
        self.run(cx);
    }

    /// Leaves the groups and shows the rows of the current one.
    fn drill_down(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).grid(cx);
        let Some(row) = grid
            .selection
            .head()
            .and_then(|(row, _)| grid.model.row_id(row))
        else {
            return;
        };
        let by = self.grouping.by.iter().enumerate();
        let conditions: Vec<_> = by
            .map(|(column, name)| {
                Condition::cell(name.clone(), grid.model.cell(row, column).text())
            })
            .collect();
        let parent = self.parent.clone();
        window.defer(cx, move |window, cx| {
            let _ = parent.update(cx, |parent, cx| {
                parent.groups = None;
                parent.add_filter(conditions, window, cx);
                cx.focus_self(window);
                cx.notify();
            });
        });
    }

    fn by_menu(this: &WeakEntity<Self>, mut menu: PopupMenu, cx: &App) -> PopupMenu {
        let Some(view) = this.upgrade() else {
            return menu;
        };
        let view = view.read(cx);
        menu = menu.scrollable(true).max_h(px(400.));
        for column in view.model.columns.iter() {
            let name = column.key.to_string();
            let is_chosen = view.grouping.by.contains(&name);
            let this = this.clone();
            menu = menu.item(
                PopupMenuItem::new(column.key.clone())
                    .checked(is_chosen)
                    .on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.change(cx, |grouping| match is_chosen {
                                true => grouping.by.retain(|other| *other != name),
                                false => grouping.by.push(name.clone()),
                            });
                        });
                    }),
            );
        }
        menu
    }

    fn total_menu(
        this: &WeakEntity<Self>,
        mut menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(view) = this.upgrade() else {
            return menu;
        };
        let columns = view.read(cx).model.columns.clone();
        for function in Function::ALL {
            let (this, columns) = (this.clone(), columns.clone());
            let title = match function {
                Function::Count => "Number of values",
                Function::Distinct => "Number of different values",
                Function::Sum => "Sum",
                Function::Average => "Average",
                Function::Min => "Smallest",
                Function::Max => "Largest",
            };
            menu = menu.submenu(title, window, cx, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(400.));
                let suitable = columns
                    .iter()
                    .filter(|column| function.suits(column.info.category));
                for column in suitable {
                    let this = this.clone();
                    let aggregate = Aggregate {
                        function,
                        column: column.key.to_string(),
                    };
                    menu = menu.item(PopupMenuItem::new(column.key.clone()).on_click(
                        move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                if !this.grouping.aggregates.contains(&aggregate) {
                                    this.change(cx, |grouping| {
                                        grouping.aggregates.push(aggregate.clone());
                                    });
                                }
                            });
                        },
                    ));
                }
                menu
            });
        }
        menu
    }
}

impl Render for GroupView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chip = |id: ElementId,
                    label: String,
                    cx: &mut Context<Self>,
                    change: fn(&mut Grouping, usize),
                    ix: usize| {
            Button::new(id)
                .label(label)
                .icon(IconName::X)
                .xsmall()
                .tooltip("Remove")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change(cx, |grouping| change(grouping, ix));
                }))
        };
        let by: Vec<_> = (0..self.grouping.by.len())
            .map(|ix| {
                let name = self.grouping.by[ix].clone();
                chip(
                    ("group-by", ix).into(),
                    name,
                    cx,
                    |grouping, ix| {
                        grouping.by.remove(ix);
                    },
                    ix,
                )
            })
            .collect();
        let totals: Vec<_> = (0..self.grouping.aggregates.len())
            .map(|ix| {
                let title = self.grouping.aggregates[ix].title();
                chip(
                    ("group-total", ix).into(),
                    title,
                    cx,
                    |grouping, ix| {
                        grouping.aggregates.remove(ix);
                    },
                    ix,
                )
            })
            .collect();
        let theme = cx.theme();
        let (this, that) = (cx.weak_entity(), cx.weak_entity());
        let parent = self.parent.clone();
        let bar = h_flex()
            .id("group-bar")
            .flex_shrink_0()
            .flex_wrap()
            .px_2()
            .py_1p5()
            .gap_1p5()
            .border_b_1()
            .border_color(theme.border)
            .text_sm()
            .child(
                Button::new("group-back")
                    .icon(IconName::ArrowLeft)
                    .label("Back to rows")
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        let _ = parent.update(cx, |parent, cx| {
                            parent.groups = None;
                            cx.focus_self(window);
                            cx.notify();
                        });
                    }),
            )
            .child(div().text_color(theme.muted_foreground).child("Group by"))
            .children(by)
            .child(
                Button::new("group-add")
                    .icon(IconName::Plus)
                    .label("Column")
                    .xsmall()
                    .ghost()
                    .dropdown_menu(move |menu, _, cx| Self::by_menu(&this, menu, cx)),
            )
            .child(div().text_color(theme.muted_foreground).child("Show"))
            .children(totals)
            .child(
                Button::new("group-add-total")
                    .icon(IconName::Plus)
                    .label("Total")
                    .xsmall()
                    .ghost()
                    .dropdown_menu(move |menu, window, cx| {
                        Self::total_menu(&that, menu, window, cx)
                    }),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(self.covers.clone()),
            );
        v_flex()
            .size_full()
            .child(bar)
            .child(div().flex_1().min_h_0().child(self.grid.clone()))
    }
}

impl GridView {
    /// Groups the rows, by the column of the current cell unless one is given.
    pub fn group_by(&mut self, column: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_group {
            return;
        }
        let model = self.model(cx).clone();
        let head = self.grid(cx).selection.head();
        let head = head.and_then(|(_, place)| Some(model.shown.get(place)?.column));
        let column = column.or(head);
        let by = column.map(|column| model.columns[column].key.to_string());
        let query = self
            .source
            .as_ref()
            .filter(|_| self.on_server)
            .map(|source| TableQuery {
                table: source.table().clone(),
                columns: source.details.columns(),
                filter: self.filter.clone(),
                ..TableQuery::default()
            });
        let covers = match (&query, self.grid(cx).is_waiting_for_more()) {
            (Some(_), _) => match self.filter.is_empty() {
                true => "All rows of the table".into(),
                false => "All rows that meet the filter".into(),
            },
            (None, true) => {
                let rows = ui::count(model.rows(), "row", "rows");
                format!("Only the {rows} loaded so far")
            }
            (None, false) => ui::count(model.rows(), "row", "rows"),
        };
        let covers = match self.has_changes(cx) && query.is_some() {
            true => format!("{covers}, without unsaved changes"),
            false => covers,
        };
        let parent = cx.weak_entity();
        let source = self.source.clone();
        let groups = cx.new(|cx| {
            let grid = cx.new(|cx| {
                let mut grid = GridView::new("", false, window, cx);
                grid.is_group = true;
                grid
            });
            let events = cx.subscribe_in(
                &grid,
                window,
                |this: &mut GroupView, _, event, window, cx| {
                    if matches!(event, GridEvent::DrillDown) {
                        this.drill_down(window, cx);
                    }
                },
            );
            let mut view = GroupView {
                parent,
                model,
                source,
                query,
                covers: covers.into(),
                grouping: Grouping {
                    by: by.into_iter().collect(),
                    aggregates: Vec::new(),
                },
                grid,
                work: Task::ready(()),
                _events: events,
            };
            view.run(cx);
            view
        });
        let grid = groups.read(cx).grid.clone();
        self.groups = Some(groups);
        window.defer(cx, move |window, cx| {
            let handle = grid.focus_handle(cx);
            window.focus(&handle, cx);
        });
        cx.notify();
    }

    pub(super) fn drill_down(&mut self, cx: &mut Context<Self>) {
        if self.is_group {
            cx.emit(GridEvent::DrillDown);
        }
    }
}
