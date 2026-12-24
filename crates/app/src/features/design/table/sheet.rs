//! The pages of a table: its columns, keys, and so on, with the fields of what
//! is selected. The designer shows them, and a model for one of its tables.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::ButtonVariants as _,
        checkbox::Checkbox,
        h_flex,
        scroll::ScrollableElement as _,
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::{Generated, ObjectKind};

use super::fields::{COUNTS, IN_ROW, Model, Page, fields, id_of};
use crate::features::{design::form::Form, query::one_line};

const ROW: Pixels = px(32.);
const DETAILS: Pixels = px(360.);

/// The columns of the list of columns. A share of the width, or a width.
const COLUMNS: [(&str, &str, Width); 6] = [
    ("name", "Name", Width::Share(1.2)),
    ("type", "Type", Width::Share(1.)),
    ("not null", "Not null", Width::Fixed(64.)),
    ("primary", "Key", Width::Fixed(40.)),
    ("default", "Default", Width::Share(1.)),
    ("comment", "Comment", Width::Share(1.2)),
];

#[derive(Clone, Copy)]
enum Width {
    Share(f32),
    Fixed(f32),
}

fn cell(width: Width) -> Div {
    let mut cell = div().min_w_0();
    match width {
        Width::Fixed(width) => cell.w(px(width)).flex_shrink_0(),
        Width::Share(share) => {
            cell.style().flex_grow = Some(share);
            cell.flex_shrink(1.).flex_basis(px(0.))
        }
    }
}

pub struct Sheet {
    /// Says when something was changed.
    pub form: Entity<Form<Model>>,
    scroll: UniformListScrollHandle,
}

/// Those that the database has.
fn columns(
    model: &Model,
) -> impl Iterator<Item = (usize, &'static (&'static str, &'static str, Width))> {
    let has_comment = model.ddl.has_comment(ObjectKind::Column);
    let all = COLUMNS.iter().enumerate();
    all.filter(move |(_, (field, ..))| has_comment || *field != "comment")
}

impl Sheet {
    pub fn new(model: Model, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = cx.new(|cx| Form::new(model, fields, window, cx));
        cx.observe(&form, |_, _, cx| cx.notify()).detach();
        Self {
            form,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn scroll_to(&self, row: usize) {
        self.scroll.scroll_to_item(row, ScrollStrategy::Center);
    }

    /// To choose one of the pages.
    pub fn tabs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let model = &self.form.read(cx).model;
        let page = model.page;
        let pages = Page::all(&model.has());
        let tabs = pages.iter().map(|page| {
            let count = model.rows(*page).len();
            Tab::new().label(match count {
                0 => page.title().to_owned(),
                _ => format!("{} {count}", page.title()),
            })
        });
        let tabs: Vec<_> = tabs.collect();
        let at = pages.iter().position(|other| *other == page);
        let form = self.form.clone();
        div()
            .min_w_0()
            .overflow_hidden()
            .child(
                TabBar::new("pages")
                    .segmented()
                    .small()
                    .selected_index(at.unwrap_or_default())
                    .children(tabs)
                    .on_click(move |ix: &usize, window, cx| {
                        let page = pages[(*ix).min(pages.len() - 1)];
                        form.update(cx, |form, cx| {
                            form.model.page = page;
                            form.model.selected = 0;
                            form.refresh(window, cx);
                        });
                    }),
            )
            .into_any_element()
    }

    /// Buttons above the list of a page.
    fn list_tools(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let model = &self.form.read(cx).model;
        let page = model.page;
        let (selected, count) = (model.selected, model.rows(page).len());
        let is_columns = page == Page::Columns;
        let can_move = |to: usize| is_columns && model.design.can_move(model.ddl, selected, to);
        let up = selected > 0 && can_move(selected - 1);
        let down = can_move(selected + 1);
        let button = |id: &'static str, icon, label: String| {
            crate::ui::button(id)
                .icon(icon)
                .label(label)
                .xsmall()
                .ghost()
        };
        let act = |act: fn(&mut Model)| {
            let form = self.form.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                form.update(cx, |form, cx| form.change("rows", window, cx, act));
            }
        };
        let added = self.form.clone();
        h_flex()
            .flex_shrink_0()
            .h(px(32.))
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                button("add", IconName::Plus, format!("Add {}", page.one())).on_click(
                    move |_, window, cx| {
                        added.update(cx, |form, cx| {
                            // Each one is a change of its own.
                            let id = format!("add {}", form.model.rows(page).len());
                            form.change(id, window, cx, |model| model.add(page));
                            focus_name(form, window, cx);
                        });
                    },
                ),
            )
            .child(
                button("remove", IconName::Trash, "Remove".into())
                    .disabled(count == 0)
                    .on_click(act(Model::remove)),
            )
            .when(is_columns && (up || down), |bar| {
                bar.child(
                    button("up", IconName::ArrowUp, "Up".into())
                        .disabled(!up)
                        .on_click(act(|model| model.shift(true))),
                )
                .child(
                    button("down", IconName::ArrowDown, "Down".into())
                        .disabled(!down)
                        .on_click(act(|model| model.shift(false))),
                )
            })
    }

    fn column_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let model = &self.form.read(cx).model;
        let Some(column) = model.design.column(ix) else {
            return div().into_any_element();
        };
        let key = column.column.name.clone();
        let selected = model.selected == ix;
        let counts = matches!(
            column.column.generated,
            Generated::IdentityAlways | Generated::IdentityByDefault
        );
        let default = match &column.column.generated {
            Generated::No => column.column.default.clone().unwrap_or_default(),
            _ if counts && !model.has().identity => COUNTS.into(),
            Generated::IdentityAlways => "Identity, always".into(),
            Generated::IdentityByDefault => "Identity, by default".into(),
            Generated::Stored(sql) | Generated::Virtual(sql) => format!("= {sql}"),
        };
        let is_written = matches!(column.column.generated, Generated::No);
        let texts = [
            column.name.to_owned(),
            short_type(&column.column.type_name),
            String::new(),
            String::new(),
            model.design.shown(model.ddl, &default),
            column.column.comment.clone().unwrap_or_default(),
        ];
        let is_new = !column.exists && model.exists();
        let is_other = model.design.before().is_some_and(|before| {
            column.exists && (column.name != key || before.column(&key) != Some(column.column))
        });
        let checked = [
            false,
            false,
            !column.column.nullable
                || !is_written && !default.starts_with('=')
                || model.is_primary(&key) && (!column.exists || !model.has().nullable_keys),
            model.is_primary(&key),
        ];
        let theme = cx.theme();
        let (muted, mono) = (theme.muted_foreground, theme.mono_font_family.clone());
        let mark = match (is_new, is_other) {
            (true, _) => theme.success,
            (_, true) => theme.warning,
            _ => transparent_black(),
        };
        let (active, hover, border) = (theme.list_active, theme.list_hover, theme.border);
        let shown: Vec<_> = columns(model).collect();
        let cells = shown.into_iter().map(|(at, (field, title, width))| {
            let id = id_of(field, &key);
            let is_flag = matches!(*field, "not null" | "primary");
            let cell = cell(*width).id(id.clone()).px_1();
            if is_flag {
                let (form, title) = (self.form.clone(), *title);
                return cell
                    .flex()
                    .justify_center()
                    .child(
                        Checkbox::new(id.clone())
                            .accessibility_label(title)
                            .checked(checked[at])
                            .on_click(move |on, window, cx| {
                                let (id, on) = (id.clone(), *on);
                                form.update(cx, |form, cx| {
                                    form.model.selected = ix;
                                    form.refresh(window, cx);
                                    form.set_flag(&id, on, window, cx);
                                });
                            }),
                    )
                    .into_any_element();
            }
            if selected && (*field != "default" || is_written) {
                let control = self.form.update(cx, |form, cx| form.control(&id, cx));
                return cell.child(control).into_any_element();
            }
            let form = self.form.clone();
            cell.h_full()
                .flex()
                .items_center()
                .cursor_text()
                .when(matches!(*field, "type" | "default"), |cell| {
                    cell.font_family(mono.clone())
                })
                .when(*field == "comment", |cell| cell.text_color(muted))
                .child(div().px_2().truncate().child(one_line(&texts[at])))
                .on_click(move |_, window, cx| {
                    let id = id.clone();
                    form.update(cx, |form, cx| {
                        form.model.selected = ix;
                        form.refresh(window, cx);
                        form.focus(&id, window, cx);
                    });
                })
                .into_any_element()
        });
        let cells: Vec<_> = cells.collect();
        h_flex()
            .id(("column", ix))
            .w_full()
            .h(ROW)
            .text_sm()
            .border_b_1()
            .border_color(border.opacity(0.5))
            .when(selected, |row| row.bg(active))
            .when(!selected, |row| row.hover(|row| row.bg(hover)))
            .child(div().w(px(3.)).h_full().flex_shrink_0().bg(mark))
            .children(cells)
            .into_any_element()
    }

    fn part_row(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let model = &self.form.read(cx).model;
        let page = model.page;
        let Some(ix) = model.rows(page).get(row).copied() else {
            return div().into_any_element();
        };
        let (name, text) = model.title(page, ix);
        let theme = cx.theme();
        let (active, hover) = (theme.list_active, theme.list_hover);
        let form = self.form.clone();
        let selected = model.selected == row;
        h_flex()
            .id(("part", row))
            .w_full()
            .h(ROW)
            .px_3()
            .gap_4()
            .text_sm()
            .border_b_1()
            .border_color(theme.border.opacity(0.5))
            .when(selected, |row| row.bg(active))
            .when(!selected, |row| row.hover(|row| row.bg(hover)))
            .child(
                cell(Width::Share(1.))
                    .truncate()
                    .when(name.is_empty(), |cell| {
                        cell.text_color(theme.muted_foreground)
                    })
                    .child(match name.is_empty() {
                        true if model.has().unnamed_constraints => "No name".to_owned(),
                        true => "No name yet".to_owned(),
                        false => name,
                    }),
            )
            .child(
                cell(Width::Share(2.))
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(one_line(&text)),
            )
            .on_click(move |_, window, cx| {
                form.update(cx, |form, cx| {
                    form.model.selected = row;
                    form.refresh(window, cx);
                });
            })
            .into_any_element()
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let model = &self.form.read(cx).model;
        let page = model.page;
        let count = model.rows(page).len();
        let theme = cx.theme();
        let head = h_flex()
            .flex_shrink_0()
            .h(px(26.))
            .pl(px(3.))
            .border_b_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .children(columns(model).map(|(_, (field, title, width))| {
                let is_flag = matches!(*field, "not null" | "primary");
                let title = div().when(!is_flag, |title| title.px_2()).child(*title);
                cell(*width)
                    .px_1()
                    .when(is_flag, |cell| cell.flex().justify_center())
                    .child(title)
            }));
        let nothing = (count == 0).then(|| {
            let text = match page {
                Page::Columns => "This table has no columns.",
                Page::Keys => "This table has no primary key.",
                Page::ForeignKeys => "This table refers to no other.",
                Page::Indexes if !model.has().unique_constraints => {
                    "There are no indexes besides the primary key."
                }
                Page::Indexes => "There are no indexes besides those of the keys.",
                Page::Checks => "There are no conditions that rows have to meet.",
                _ => "There are no policies.",
            };
            div()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(text)
        });
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.list_tools(cx))
            .when(page == Page::Columns, |list| list.child(head))
            .children(nothing)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list(
                            "rows",
                            count,
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                let rows = range.map(|ix| match page {
                                    Page::Columns => this.column_row(ix, cx),
                                    _ => this.part_row(ix, cx),
                                });
                                rows.collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }

    fn page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.form.read(cx).model.page;
        let rows = self.form.update(cx, |form, cx| {
            let key = form.model.at().and_then(|ix| form.model.design.column(ix));
            let key = key.map(|column| column.column.name.clone());
            match (page, key) {
                (Page::Columns, Some(key)) => {
                    let without = IN_ROW.map(|field| id_of(field, &key));
                    let without: Vec<&str> = without.iter().map(AsRef::as_ref).collect();
                    form.rows(&without, cx)
                }
                _ => form.rows(&[], cx),
            }
        });
        let details = div()
            .id("details")
            .h_full()
            .overflow_y_scroll()
            .p_3()
            .child(rows);
        h_flex().size_full().items_start().map(|view| match page {
            Page::Table => view.child(details.w(px(640.)).max_w_full()),
            _ => view.child(self.list(cx)).child(
                details
                    .w(DETAILS)
                    .flex_shrink_0()
                    .border_l_1()
                    .border_color(cx.theme().border),
            ),
        })
    }
}

impl Render for Sheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.page(cx))
    }
}

/// The usual short names, as the long ones rarely fit.
fn short_type(name: &str) -> String {
    name.replace("timestamp with time zone", "timestamptz")
        .replace("timestamp without time zone", "timestamp")
        .replace("time with time zone", "timetz")
        .replace("time without time zone", "time")
        .replace("character varying", "varchar")
}

/// So that one can go on typing after something was added.
fn focus_name(form: &Form<Model>, window: &mut Window, cx: &mut App) {
    let model = &form.model;
    let column = model.at().and_then(|ix| model.design.column(ix));
    match (model.page, column) {
        (Page::Columns, Some(column)) => {
            form.focus(&id_of("name", &column.column.name), window, cx);
        }
        _ => form.focus_first(window, cx),
    }
}
