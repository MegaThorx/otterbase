//! Filtering and sorting, and the bar where the user says how.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    TypeCategory,
    data::{Condition, Filter, Operator},
};

use super::{GridEvent, GridView};
use crate::ui;

/// What an operator is called, which depends on the values.
fn title(operator: Operator, category: TypeCategory) -> &'static str {
    let is_time = category == TypeCategory::DateTime;
    match operator {
        Operator::Is => "is",
        Operator::IsNot => "is not",
        Operator::Less if is_time => "is before",
        Operator::Less => "is less than",
        Operator::LessOrEqual if is_time => "is at the latest",
        Operator::LessOrEqual => "is at most",
        Operator::Greater if is_time => "is after",
        Operator::Greater => "is greater than",
        Operator::GreaterOrEqual if is_time => "is at the earliest",
        Operator::GreaterOrEqual => "is at least",
        Operator::Between => "is between",
        Operator::Contains => "contains",
        Operator::ContainsNot => "doesn't contain",
        Operator::StartsWith => "starts with",
        Operator::EndsWith => "ends with",
        Operator::Matches => "matches the pattern",
        Operator::In => "is one of",
        Operator::NotIn => "is none of",
        Operator::IsNull => "is NULL",
        Operator::IsNotNull => "is not NULL",
    }
}

struct Row {
    column: SharedString,
    operator: Operator,
    value: Entity<InputState>,
    _events: Subscription,
}

pub struct FilterBar {
    view: WeakEntity<GridView>,
    columns: Vec<(SharedString, TypeCategory)>,
    rows: Vec<Row>,
    any: bool,
    /// Only the server understands SQL.
    sql: Option<Entity<InputState>>,
    error: Option<SharedString>,
    _events: Option<Subscription>,
}

impl FilterBar {
    fn new(
        view: WeakEntity<GridView>,
        columns: Vec<(SharedString, TypeCategory)>,
        filter: &Filter,
        on_server: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sql = on_server.then(|| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Condition in SQL, such as price > 10 and sold is null")
                    .default_value(filter.sql.clone())
            })
        });
        let events = sql
            .as_ref()
            .map(|sql| cx.subscribe_in(sql, window, Self::typed));
        let mut this = Self {
            view,
            columns,
            rows: Vec::new(),
            any: filter.any,
            sql,
            error: None,
            _events: events,
        };
        for condition in &filter.conditions {
            this.push(condition.clone(), window, cx);
        }
        this
    }

    fn typed(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::PressEnter { .. } = event {
            self.apply(window, cx);
        }
    }

    fn push(&mut self, condition: Condition, window: &mut Window, cx: &mut Context<Self>) {
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Value")
                .default_value(condition.value)
        });
        let events = cx.subscribe_in(&value, window, Self::typed);
        self.rows.push(Row {
            column: condition.column.into(),
            operator: condition.operator,
            value,
            _events: events,
        });
        cx.notify();
    }

    /// Adds a condition for this column and waits for its value.
    fn start(&mut self, column: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let operator = match self.category(&column) {
            TypeCategory::Text => Operator::Contains,
            _ => Operator::Is,
        };
        self.push(Condition::new(column, operator, ""), window, cx);
        if let Some(row) = self.rows.last() {
            row.value.update(cx, |value, cx| value.focus(window, cx));
        }
    }

    fn category(&self, column: &str) -> TypeCategory {
        let known = self.columns.iter().find(|(name, _)| name == column);
        known.map_or(TypeCategory::Other, |(_, category)| *category)
    }

    fn filter(&self, cx: &App) -> Filter {
        let conditions = self.rows.iter().map(|row| {
            let value = match row.operator.needs_value() {
                true => row.value.read(cx).value().to_string(),
                false => String::new(),
            };
            Condition::new(row.column.clone(), row.operator, value)
        });
        Filter {
            conditions: conditions.collect(),
            any: self.any,
            sql: self
                .sql
                .as_ref()
                .map(|sql| sql.read(cx).value().to_string())
                .unwrap_or_default(),
        }
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.filter(cx);
        let view = self.view.clone();
        let this = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let result = view.update(cx, |view, cx| view.apply_filter(filter, window, cx));
            let _ = this.update(cx, |this, cx| {
                this.error = result.ok().and_then(Result::err);
                cx.notify();
            });
        });
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        if let Some(sql) = &self.sql {
            sql.update(cx, |sql, cx| sql.set_value("", window, cx));
        }
        self.apply(window, cx);
    }

    fn condition(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = &self.rows[ix];
        let category = self.category(&row.column);
        let on_server = self.sql.is_some();
        let columns = self.columns.clone();
        let (this, that) = (cx.weak_entity(), cx.weak_entity());
        let operator = row.operator;
        let theme = cx.theme();
        h_flex()
            .id(("condition", ix))
            .h(px(28.))
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .child(
                Button::new(("condition-column", ix))
                    .label(row.column.clone())
                    .xsmall()
                    .ghost()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(360.));
                        for (name, _) in &columns {
                            let (this, name) = (this.clone(), name.clone());
                            menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                move |_, _, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        this.rows[ix].column = name.clone();
                                        cx.notify();
                                    });
                                },
                            ));
                        }
                        menu
                    }),
            )
            .child(
                Button::new(("condition-operator", ix))
                    .label(title(operator, category))
                    .xsmall()
                    .ghost()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for other in Operator::ALL {
                            if other == Operator::Matches && !on_server {
                                continue;
                            }
                            let this = that.clone();
                            menu = menu.item(
                                PopupMenuItem::new(title(other, category))
                                    .checked(other == operator)
                                    .on_click(move |_, window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.rows[ix].operator = other;
                                            match other.needs_value() {
                                                true => {
                                                    let value = this.rows[ix].value.clone();
                                                    value.update(cx, |value, cx| {
                                                        value.focus(window, cx);
                                                    });
                                                }
                                                false => this.apply(window, cx),
                                            }
                                            cx.notify();
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .when(operator.needs_value(), |group| {
                let hint = match operator {
                    Operator::In | Operator::NotIn => "a, b, c",
                    Operator::Between => "from .. to",
                    _ => "",
                };
                group
                    .child(
                        div().w(px(150.)).child(
                            Input::new(&row.value)
                                .xsmall()
                                .appearance(false)
                                .aria_label("Value of the condition"),
                        ),
                    )
                    .when(!hint.is_empty(), |group| {
                        group.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(hint),
                        )
                    })
            })
            .child(
                Button::new(("condition-remove", ix))
                    .icon(IconName::X)
                    .xsmall()
                    .ghost()
                    .accessibility_label("Remove the condition")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.rows.remove(ix);
                        this.apply(window, cx);
                        cx.notify();
                    })),
            )
    }
}

impl Render for FilterBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let conditions: Vec<_> = (0..self.rows.len())
            .map(|ix| self.condition(ix, cx).into_any_element())
            .collect();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let this = cx.weak_entity();
        let columns = self.columns.clone();
        let any = self.any;
        v_flex()
            .id("filter-bar")
            .flex_shrink_0()
            .px_2()
            .py_1p5()
            .gap_1p5()
            .border_b_1()
            .border_color(theme.border)
            .text_sm()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1p5()
                    .when(self.rows.len() > 1, |line| {
                        line.child(
                            Button::new("filter-any")
                                .label(match any {
                                    true => "Rows that meet any of",
                                    false => "Rows that meet all of",
                                })
                                .xsmall()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.any = !this.any;
                                    this.apply(window, cx);
                                })),
                        )
                    })
                    .children(conditions)
                    .child(
                        Button::new("filter-add")
                            .icon(IconName::Plus)
                            .label("Condition")
                            .xsmall()
                            .ghost()
                            .dropdown_menu(move |mut menu, _, _| {
                                menu = menu.scrollable(true).max_h(px(360.));
                                for (name, _) in &columns {
                                    let (this, name) = (this.clone(), name.clone());
                                    menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                        move |_, window, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                this.start(name.clone(), window, cx);
                                            });
                                        },
                                    ));
                                }
                                menu
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("filter-apply")
                            .label("Apply")
                            .xsmall()
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    )
                    .child(
                        Button::new("filter-clear")
                            .label("Clear")
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx))),
                    ),
            )
            .children(self.sql.as_ref().map(|sql| {
                h_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child("WHERE"))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(sql).xsmall().aria_label("Condition in SQL")),
                    )
            }))
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_color(cx.theme().danger).child(error)),
            )
    }
}

impl GridView {
    pub fn toggle_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.filter_bar.is_some() {
            true => {
                self.filter_bar = None;
                cx.focus_self(window);
                cx.notify();
            }
            false => self.show_filter(window, cx),
        }
    }

    pub(super) fn show_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter_bar.is_some() || self.is_group {
            return;
        }
        let columns = self.model(cx).columns.iter();
        let columns = columns.map(|column| (column.key.clone(), column.info.category));
        let columns = columns.collect();
        let view = cx.weak_entity();
        let (filter, on_server) = (self.filter.clone(), self.on_server);
        self.filter_bar =
            Some(cx.new(|cx| FilterBar::new(view, columns, &filter, on_server, window, cx)));
        cx.notify();
    }

    /// Starts a condition for this column.
    pub(super) fn add_condition(
        &mut self,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_filter(window, cx);
        let name = self.model(cx).columns[column].key.clone();
        if let Some(bar) = &self.filter_bar {
            bar.update(cx, |bar, cx| bar.start(name, window, cx));
        }
    }

    /// Shows only rows with the value of the current cell, or only others.
    pub fn filter_by_value(
        &mut self,
        operator: Operator,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((column, value)) = self.head_value(cx) else {
            return self.refuse("Select a cell first.", cx);
        };
        let name = self.model(cx).columns[column].key.to_string();
        let condition = match (value, operator) {
            (Some(value), operator) => Condition::new(name, operator, value),
            (None, Operator::Is) => Condition::new(name, Operator::IsNull, ""),
            (None, _) => Condition::new(name, Operator::IsNotNull, ""),
        };
        self.add_filter(vec![condition], window, cx);
    }

    /// Adds conditions to the filter there is.
    pub(super) fn add_filter(
        &mut self,
        conditions: Vec<Condition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut filter = self.filter.clone();
        // “Any of” would let more rows in instead of fewer.
        if filter.conditions.len() > 1 && filter.any {
            return self.refuse(
                "The filter shows rows that meet any condition. Change that to all first.",
                cx,
            );
        }
        filter.any = false;
        for condition in conditions {
            if !filter.conditions.contains(&condition) {
                filter.conditions.push(condition);
            }
        }
        if let Err(why) = self.apply_filter(filter, window, cx) {
            self.refuse(why, cx);
        }
        // The bar shows what was added.
        self.when_applied(window, cx);
    }

    fn when_applied(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_changes(cx) || !self.on_server {
            self.filter_bar = None;
            self.show_filter(window, cx);
        }
    }

    pub(super) fn apply_filter(
        &mut self,
        filter: Filter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        if !self.on_server {
            self.filter = filter;
            self.arrange(cx);
            return Ok(());
        }
        if let Some(source) = &self.source {
            filter.where_sql(&source.details.columns(), source.dialect)?;
        }
        self.when_saved(window, cx, move |this, _, cx| {
            this.filter = filter.clone();
            cx.emit(GridEvent::Requery);
        });
        Ok(())
    }

    /// Sorts by a column, in place of the order there is or below it. `None`
    /// takes the next of ascending, descending, and not at all.
    pub fn sort_by(
        &mut self,
        column: usize,
        descending: Option<bool>,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut sort = self.grid(cx).sort.clone();
        let now = sort.iter().position(|(other, _)| *other == column);
        let next = match (descending, now.map(|ix| sort[ix].1)) {
            (Some(descending), _) => Some(descending),
            (None, None) => Some(false),
            (None, Some(false)) => Some(true),
            (None, Some(true)) => None,
        };
        if !extend {
            sort.retain(|(other, _)| *other == column);
        }
        let now = sort.iter().position(|(other, _)| *other == column);
        match (now, next) {
            (Some(ix), Some(descending)) => sort[ix].1 = descending,
            (Some(ix), None) => drop(sort.remove(ix)),
            (None, Some(descending)) => sort.push((column, descending)),
            (None, None) => {}
        }
        self.set_sort(sort, window, cx);
    }

    pub fn clear_sort(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_sort(Vec::new(), window, cx);
    }

    fn set_sort(&mut self, sort: Vec<(usize, bool)>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.on_server {
            self.change_grid(cx, |grid| grid.sort = sort);
            return self.arrange(cx);
        }
        self.when_saved(window, cx, move |this, _, cx| {
            this.change_grid(cx, |grid| grid.sort = sort.clone());
            cx.emit(GridEvent::Requery);
        });
    }

    /// Filters and sorts the loaded rows on another thread.
    pub(super) fn arrange(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid(cx);
        let (model, sort) = (grid.model.clone(), grid.sort.clone());
        let filter = self.filter.clone();
        if filter.conditions.is_empty() && sort.is_empty() {
            self.arranging = Task::ready(());
            self.change_model(cx, |model| model.set_order(None));
            return cx.notify();
        }
        self.arranging = cx.spawn(async move |this, cx| {
            let loaded = model.loaded();
            let work = async move { model.arrange(&filter, &sort) };
            let order = cx.background_spawn(work).await;
            let _ = this.update(cx, |this, cx| {
                // Rows came or were saved meanwhile.
                if this.model(cx).loaded() != loaded {
                    return this.arrange(cx);
                }
                this.change_grid(cx, |grid| {
                    let head = grid.selection.head();
                    let row = head.and_then(|(row, _)| grid.model.row_id(row));
                    grid.model.set_order(order);
                    grid.selection.clear();
                    // The current cell stays the same one.
                    if let (Some((_, column)), Some(row)) = (head, row)
                        && let Some(row) = grid.model.place(row)
                    {
                        grid.selection
                            .select(super::selection::Unit::Cells, row, column);
                    }
                });
                cx.notify();
            });
        });
    }

    /// Says what a filter and order in memory cover.
    pub(super) fn arranged_text(&self, cx: &App) -> Option<SharedString> {
        let grid = self.grid(cx);
        let has_filter = !self.filter.conditions.is_empty();
        if self.on_server || (!has_filter && grid.sort.is_empty()) {
            return None;
        }
        let model = &grid.model;
        let loaded = ui::count(model.existing(), "row", "rows");
        let is_partial = grid.is_waiting_for_more();
        Some(match (has_filter, is_partial) {
            (true, true) => {
                let shown = ui::grouped(model.rows() - model.edits.new_rows().len());
                format!("{shown} of the {loaded} loaded so far").into()
            }
            (true, false) => {
                let shown = ui::grouped(model.rows() - model.edits.new_rows().len());
                format!("{shown} of {loaded}").into()
            }
            (false, true) => format!("Only the {loaded} loaded so far are sorted").into(),
            (false, false) => return None,
        })
    }
}
