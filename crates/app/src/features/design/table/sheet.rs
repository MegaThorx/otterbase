//! The pages of a table: its columns, keys, and so on, with the fields of what
//! is selected. The designer shows them, and a model for one of its tables.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, checkbox::Checkbox, h_flex,
        scroll::ScrollableElement as _, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::{Generated, ObjectKind};

use super::fields::{COUNTS, IN_ROW, Model, Page, fields, id_of};
use crate::{
    features::{design::form::Form, query::one_line},
    ui::{self, ActiveLook as _, Letters as _, size},
};

const ROW: f32 = 36.;
const DETAILS: f32 = 350.;

/// The columns of the list of columns. A share of the width, or a width.
const COLUMNS: [(&str, &str, Width); 6] = [
    ("name", "Name", Width::Share(1.2)),
    ("type", "Type", Width::Share(1.)),
    ("not null", "Not null", Width::Fixed(72.)),
    ("primary", "Key", Width::Fixed(52.)),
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
        Width::Fixed(width) => cell.w(size(width)).flex_shrink_0(),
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
    focus_handle: FocusHandle,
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
            focus_handle: cx.focus_handle(),
        }
    }

    /// Adds something, and shows it.
    pub fn add(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.form.update(cx, |form, cx| {
            form.model.page = page;
            form.refresh(window, cx);
            add(form, page, window, cx);
            form.model.selected
        });
        self.scroll_to(at);
        cx.notify();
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
            match count {
                0 => page.title().to_owned(),
                _ => format!("{} {count}", page.title()),
            }
        });
        let tabs: Vec<_> = tabs.collect();
        let at = pages.iter().position(|other| *other == page);
        let form = self.form.clone();
        // They can be scrolled where there is no room for all.
        div()
            .id("pages-of-table")
            .min_w_0()
            .overflow_x_scroll()
            .child(ui::segments("pages", tabs, at, move |ix, window, cx| {
                let page = pages[ix.min(pages.len() - 1)];
                form.update(cx, |form, cx| {
                    form.model.page = page;
                    form.model.selected = 0;
                    form.refresh(window, cx);
                });
            }))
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
        let button = |id: &'static str, icon, label: String| ui::ghost_button(id, label).icon(icon);
        let act = |act: fn(&mut Model)| {
            let (form, focus) = (self.form.clone(), self.focus_handle.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                // The field that had it may go, and then no shortcut would work.
                focus.focus(window, cx);
                form.update(cx, |form, cx| form.change("rows", window, cx, act));
            }
        };
        let added = self.form.clone();
        h_flex()
            .flex_shrink_0()
            .h(size(38.))
            .px(size(12.))
            .pb(size(6.))
            .gap(size(2.))
            .child(
                button("add", IconName::Plus, format!("Add {}", page.one())).on_click(
                    move |_, window, cx| {
                        added.update(cx, |form, cx| add(form, page, window, cx));
                    },
                ),
            )
            .child(
                button("remove", IconName::Minus, "Remove".into())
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
        let before = model.design.before().filter(|_| column.exists);
        let before = before.and_then(|before| before.column(&key));
        // By the fields of `COLUMNS`. Whether it is in the key isn't its own.
        let changed = before.map_or([is_new; 6], |before| {
            let now = column.column;
            [
                column.name != key,
                before.type_name != now.type_name,
                before.nullable != now.nullable,
                false,
                before.default != now.default || before.generated != now.generated,
                before.comment != now.comment,
            ]
        });
        let is_other = before.is_some_and(|before| column.name != key || before != column.column);
        let checked = [
            false,
            false,
            !column.column.nullable
                || !is_written && !default.starts_with('=')
                || model.is_primary(&key) && (!column.exists || !model.has().nullable_keys),
            model.is_primary(&key),
        ];
        let look = *cx.look();
        let mono = cx.theme().mono_font_family.clone();
        let mark = match (is_new, is_other) {
            (true, _) => look.success,
            (_, true) => look.warning,
            _ => transparent_black(),
        };
        let marked = if is_new { look.added } else { look.changed };
        let shown: Vec<_> = columns(model).collect();
        let cells = shown.into_iter().map(|(at, (field, title, width))| {
            let id = id_of(field, &key);
            let is_flag = matches!(*field, "not null" | "primary");
            let is_marked = changed[at] && !selected;
            let cell = cell(*width)
                .id(id.clone())
                .px(size(4.))
                .h_full()
                .flex()
                .items_center()
                .when(is_marked, |cell| cell.bg(marked).text_color(look.text));
            if is_flag {
                let (form, title) = (self.form.clone(), *title);
                return cell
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
            cell.cursor_text()
                .when(matches!(*field, "type" | "default"), |cell| {
                    cell.font_family(mono.clone())
                })
                .child(div().px(size(8.)).truncate().child(one_line(&texts[at])))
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
            .h(size(ROW))
            .body()
            .border_b_1()
            .border_color(look.row_line)
            .when(selected, |row| row.bg(look.chosen))
            .when(!selected, |row| row.hover(|row| row.bg(look.window)))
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
        let look = *cx.look();
        let form = self.form.clone();
        let selected = model.selected == row;
        // Nothing quieter can be read on what is chosen.
        let quiet = if selected { look.text } else { look.quiet };
        h_flex()
            .id(("part", row))
            .w_full()
            .h(size(ROW))
            .px(size(16.))
            .gap(size(16.))
            .body()
            .border_b_1()
            .border_color(look.row_line)
            .when(selected, |row| row.bg(look.chosen))
            .when(!selected, |row| row.hover(|row| row.bg(look.window)))
            .child(
                cell(Width::Share(1.))
                    .truncate()
                    .when(name.is_empty(), |cell| cell.text_color(quiet))
                    .child(match name.is_empty() {
                        true if model.has().unnamed_constraints => "No name".to_owned(),
                        true => "No name yet".to_owned(),
                        false => name,
                    }),
            )
            .child(
                cell(Width::Share(2.))
                    .truncate()
                    .text_color(quiet)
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
        let look = *cx.look();
        let head = ui::list_head(cx)
            .px_0()
            .pl(px(3.))
            .gap_0()
            .children(columns(model).map(|(_, (field, title, width))| {
                let is_flag = matches!(*field, "not null" | "primary");
                let title = div()
                    .when(!is_flag, |title| title.px(size(8.)))
                    .child(*title);
                cell(*width)
                    .px(size(4.))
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
            div().p(size(16.)).body().text_color(look.quiet).child(text)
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
            .p(size(14.))
            .child(rows);
        h_flex().size_full().items_start().map(|view| match page {
            Page::Table => view.child(details.w(size(640.)).max_w_full()),
            _ => view.child(self.list(cx)).child(
                details
                    // The list needs the room more in a small window.
                    .w(relative(0.34))
                    .min_w(size(DETAILS * 0.7))
                    .max_w(size(DETAILS))
                    .flex_shrink_0()
                    .border_l_1()
                    .border_color(cx.look().line),
            ),
        })
    }
}

impl Render for Sheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(self.page(cx))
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

fn add(form: &mut Form<Model>, page: Page, window: &mut Window, cx: &mut Context<Form<Model>>) {
    // Each one is a change of its own.
    let id = format!("add {}", form.model.rows(page).len());
    form.change(id, window, cx, |model| model.add(page));
    focus_name(form, window, cx);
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
