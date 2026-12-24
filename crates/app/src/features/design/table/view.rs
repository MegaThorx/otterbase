use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        resizable::{resizable_panel, v_resizable},
        scroll::ScrollableElement as _,
        spinner::Spinner,
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::Generated;

use super::{
    Reading, TableDesigner,
    fields::{COUNTS, IN_ROW, Model, Page, id_of},
};
use crate::{
    features::{design::form::Form, query::one_line},
    ui,
};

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

impl TableDesigner {
    fn toolbar(&self, form: &Entity<Form<Model>>, cx: &mut Context<Self>) -> impl IntoElement {
        let model = &form.read(cx).model;
        let (page, exists) = (model.page, model.exists());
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
        let busy = self.is_busy(cx);
        let tool = |id: &'static str, icon: IconName, title: &'static str| {
            Button::new(id)
                .icon(icon)
                .small()
                .ghost()
                .tooltip(title)
                .accessibility_label(title)
        };
        let turned = form.clone();
        h_flex()
            .flex_shrink_0()
            .h_10()
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().min_w_0().overflow_hidden().child(
                    TabBar::new("pages")
                        .segmented()
                        .small()
                        .selected_index(at.unwrap_or_default())
                        .children(tabs)
                        .on_click(cx.listener(move |_, ix: &usize, window, cx| {
                            let page = pages[(*ix).min(pages.len() - 1)];
                            turned.update(cx, |form, cx| {
                                form.model.page = page;
                                form.model.selected = 0;
                                form.refresh(window, cx);
                            });
                        })),
                ),
            )
            .child(div().flex_1())
            .child(
                tool("undo", IconName::Undo2, "Undo")
                    .disabled(self.undo.is_empty() || busy)
                    .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx))),
            )
            .child(
                tool("redo", IconName::Redo2, "Redo")
                    .disabled(self.redo.is_empty() || busy)
                    .on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx))),
            )
            .child(
                tool("reset", IconName::RotateCcw, "Drop all changes")
                    .disabled(!self.is_changed || busy)
                    .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
            )
            .when(exists, |bar| {
                bar.child(
                    tool("refresh", IconName::RefreshCw, "Read it again")
                        .disabled(self.is_working(cx))
                        .on_click(cx.listener(|this, _, window, cx| this.read(window, cx))),
                )
            })
            .child(
                Button::new("save")
                    .label(if exists { "Save" } else { "Create table" })
                    .small()
                    .primary()
                    .disabled(
                        busy || self.theirs.is_some()
                            || matches!(self.reading, Reading::Offline)
                            || self.pane.read(cx).plan.is_none(),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.save_changes(window, cx))),
            )
    }

    /// Buttons above the list of a page.
    fn list_tools(&self, form: &Entity<Form<Model>>, cx: &mut Context<Self>) -> impl IntoElement {
        let model = &form.read(cx).model;
        let page = model.page;
        let (selected, count) = (model.selected, model.rows(page).len());
        let is_columns = page == Page::Columns;
        let can_move = |to: usize| is_columns && model.design.can_move(model.ddl, selected, to);
        let up = selected > 0 && can_move(selected - 1);
        let down = can_move(selected + 1);
        let button = |id: &'static str, icon, label: String| {
            Button::new(id).icon(icon).label(label).xsmall().ghost()
        };
        let act = |act: fn(&mut Model)| {
            let form = form.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                form.update(cx, |form, cx| form.change("rows", window, cx, act));
            }
        };
        let added = form.clone();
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

    fn column_row(
        &self,
        form: &Entity<Form<Model>>,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model = &form.read(cx).model;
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
                || model.is_primary(&key),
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
        let cells = COLUMNS
            .iter()
            .enumerate()
            .map(|(at, (field, title, width))| {
                let id = id_of(field, &key);
                let is_flag = matches!(*field, "not null" | "primary");
                let cell = cell(*width).id(id.clone()).px_1();
                if is_flag {
                    let (form, title) = (form.clone(), *title);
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
                    let control = form.update(cx, |form, cx| form.control(&id, cx));
                    return cell.child(control).into_any_element();
                }
                let form = form.clone();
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

    fn part_row(
        &self,
        form: &Entity<Form<Model>>,
        row: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model = &form.read(cx).model;
        let page = model.page;
        let Some(ix) = model.rows(page).get(row).copied() else {
            return div().into_any_element();
        };
        let (name, text) = model.title(page, ix);
        let theme = cx.theme();
        let (active, hover) = (theme.list_active, theme.list_hover);
        let form = form.clone();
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

    fn list(&self, form: &Entity<Form<Model>>, cx: &mut Context<Self>) -> impl IntoElement {
        let model = &form.read(cx).model;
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
            .children(COLUMNS.iter().map(|(field, title, width)| {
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
        let form = form.clone();
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.list_tools(&form, cx))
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
                                    Page::Columns => this.column_row(&form, ix, cx),
                                    _ => this.part_row(&form, ix, cx),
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

    fn page(&self, form: &Entity<Form<Model>>, cx: &mut Context<Self>) -> impl IntoElement {
        let page = form.read(cx).model.page;
        let rows = form.update(cx, |form, cx| {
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
            _ => view.child(self.list(form, cx)).child(
                details
                    .w(DETAILS)
                    .flex_shrink_0()
                    .border_l_1()
                    .border_color(cx.theme().border),
            ),
        })
    }

    fn conflict(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let now = self.theirs.as_ref()?;
        let is_there = self
            .table
            .as_ref()
            .is_some_and(|t| now.relation(t).is_some());
        let text = match is_there {
            true => "Somebody else has changed this table since you opened it.",
            false => "Somebody else has dropped or renamed this table since you opened it.",
        };
        let theme = cx.theme();
        let button =
            |id: &'static str, label: &'static str| Button::new(id).label(label).xsmall().outline();
        Some(
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_sm()
                .bg(theme.warning.opacity(0.12))
                .border_b_1()
                .border_color(theme.warning.opacity(0.4))
                .child(div().flex_1().min_w_0().child(text))
                .when(is_there, |bar| {
                    bar.child(
                        button("show-theirs", "Show their changes").on_click(
                            cx.listener(|this, _, window, cx| this.show_theirs(window, cx)),
                        ),
                    )
                    .child(
                        button("take-theirs", "Drop mine").on_click(
                            cx.listener(|this, _, window, cx| this.take_theirs(window, cx)),
                        ),
                    )
                })
                .child(
                    button(
                        "keep-mine",
                        match is_there {
                            true => "Put mine on top",
                            false => "Make it a new table",
                        },
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.keep_mine(window, cx))),
                ),
        )
    }

    fn sql(&self, form: &Entity<Form<Model>>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let model = &form.read(cx).model;
        let concurrently = model.exists() && model.has().concurrent_indexes;
        let runner = self.runner.read(cx);
        let has_news = runner.is_running() || runner.error().is_some();
        v_flex()
            .size_full()
            .when(has_news, |view| {
                view.child(
                    div()
                        .flex_shrink_0()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(self.runner.clone()),
                )
            })
            .child(div().flex_1().min_h_0().child(self.pane.clone()))
            .when(concurrently, |view| {
                view.child(
                    h_flex()
                        .flex_shrink_0()
                        .px_3()
                        .py_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            ui::checkbox("concurrently", "Build indexes without blocking writes")
                                .checked(self.concurrently)
                                .on_click(cx.listener(|this, on: &bool, _, cx| {
                                    this.concurrently = *on;
                                    this.write(cx);
                                    cx.notify();
                                })),
                        ),
                )
            })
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

impl Render for TableDesigner {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = v_flex()
            .size_full()
            .key_context(super::super::CONTEXT)
            .track_focus(&self.focus_handle);
        let message = |text: SharedString| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let connect = |cx: &mut Context<Self>| {
            Button::new("connect")
                .label("Connect")
                .outline()
                .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
        };
        let Some(form) = self.form.clone() else {
            return view.child(match &self.reading {
                Reading::Offline => {
                    message("This tab needs its connection.".into()).child(connect(cx))
                }
                Reading::Failed(error) => message(error.clone()),
                _ => message(SharedString::default()).child(Spinner::new()),
            });
        };
        let offline = matches!(self.reading, Reading::Offline).then(|| {
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_sm()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().child("Saving needs the connection."))
                .child(connect(cx).xsmall())
        });
        let failed = match &self.reading {
            Reading::Failed(error) => Some(ui::banner(error.clone(), true, cx)),
            _ => None,
        };
        view.child(self.toolbar(&form, cx))
            .children(offline)
            .children(failed)
            .children(self.conflict(cx))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("design-panels")
                        .child(resizable_panel().child(self.page(&form, cx)))
                        .child(resizable_panel().size(px(230.)).child(self.sql(&form, cx))),
                ),
            )
    }
}
