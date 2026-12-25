use super::{Reading, Sheet, TableDesigner, fields::Model};
use crate::{
    features::design::form::Form,
    registry::Document as _,
    ui::{self, ActiveLook as _, Letters as _, Scene, menus::Entry, size},
};
use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Icon, h_flex,
        resizable::{resizable_panel, v_resizable},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};

impl TableDesigner {
    fn toolbar(&self, form: &Entity<Form<Model>>, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self
            .sheet
            .clone()
            .map(|sheet| sheet.update(cx, Sheet::tabs));
        let model = &form.read(cx).model;
        let exists = model.exists();
        let busy = self.is_busy(cx);
        let can_drop = self.is_changed && !busy;
        let can_redo = !self.redo.is_empty() && !busy;
        let can_read = exists && !self.is_working(cx);
        let this = cx.weak_entity();
        let more = move |_: &mut Window, _: &mut App| {
            type Act = fn(&mut TableDesigner, &mut Window, &mut Context<TableDesigner>);
            let entry = |title: &'static str, group, act: Act| {
                let this = this.clone();
                Entry::new(title, group, move |window, cx| {
                    let _ = this.update(cx, |this, cx| act(this, window, cx));
                })
            };
            let redo = entry("Redo", "1 step", |this, window, cx| {
                this.step(false, window, cx);
            });
            let read = entry("Read it again", "2 read", TableDesigner::read);
            let drop = entry("Drop all changes", "3 drop", TableDesigner::reset);
            let all = [
                (can_redo, redo),
                (can_read, read),
                (can_drop, drop.danger()),
            ];
            let all = all.into_iter().filter(|(works, _)| *works);
            all.map(|(_, entry)| entry).collect()
        };
        let has_more = can_redo || can_read || can_drop;
        let asks = self.pane.read(cx).is_serious();
        ui::bar()
            .px(size(12.))
            .gap(size(6.))
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(size(220.))
                    .pr(size(8.))
                    .truncate()
                    .part_title()
                    .child(match &self.table {
                        Some(table) => table.to_string().into(),
                        None => self.title(cx),
                    }),
            )
            .children(tabs)
            .child(ui::gap())
            .child(
                ui::icon_button("undo", IconName::Undo2, "Undo", cx)
                    .disabled(self.undo.is_empty() || busy)
                    .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx))),
            )
            .when(has_more, |bar| {
                bar.child(ui::menus::more_button("more", more, cx))
            })
            .child(
                ui::primary_button(
                    "save",
                    match (exists, asks) {
                        (false, _) => "Create table",
                        // It is asked for once more.
                        (true, true) => "Save…",
                        (true, false) => "Save",
                    },
                )
                .disabled(
                    busy || self.theirs.is_some()
                        || matches!(self.reading, Reading::Offline)
                        || !self.pane.read(cx).has_plan(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.save_changes(window, cx))),
            )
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
        let button = ui::plain_button;
        Some(
            h_flex()
                .flex_shrink_0()
                .mx(size(12.))
                .mb(size(8.))
                .px(size(14.))
                .py(size(8.))
                .gap(size(8.))
                .rounded(size(12.))
                .bg(cx.look().window)
                .body()
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size(size(16.))
                        .flex_shrink_0()
                        .text_color(cx.look().warning),
                )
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

    /// What the changes lead to: what to know about them, and their SQL.
    fn outcome(&self, form: &Entity<Form<Model>>, cx: &mut Context<Self>) -> impl IntoElement {
        let model = &form.read(cx).model;
        let exists = model.exists();
        let pane = self.pane.read(cx);
        let has_plan = pane.has_plan();
        // Only where it makes a difference.
        let concurrently = exists && model.has().concurrent_indexes && pane.has_indexes();
        let runner = self.runner.read(cx);
        let has_news = runner.is_running() || runner.error().is_some();
        // They stand on the same color as the card would have.
        let notes = pane.notes(cx);
        let is_calm = has_plan && notes.is_empty();
        let sql = has_plan.then(|| pane.sql(cx).flex_1().min_w_0().h_full());
        let notes = v_flex()
            .id("outcome")
            .h_full()
            .min_w_0()
            .map(|notes| match has_plan {
                true => notes.w(size(400.)).flex_shrink_0(),
                false => notes.flex_1(),
            })
            .overflow_y_scroll()
            .gap(size(10.))
            .child(div().part_title().text_size(size(15.)).child(match exists {
                true => "What happens on save",
                false => "What creates it",
            }))
            .when(has_news, |notes| notes.child(self.runner.clone()))
            .children(notes)
            .when(is_calm, |notes| {
                notes.child(
                    div()
                        .body()
                        .text_color(cx.look().quiet)
                        .child("There is nothing to be careful with."),
                )
            })
            .when(concurrently, |notes| {
                notes.child(
                    ui::checkbox("concurrently", "Build indexes without blocking writes")
                        .checked(self.concurrently)
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            this.concurrently = *on;
                            this.write(cx);
                            cx.notify();
                        })),
                )
            });
        h_flex()
            .size_full()
            .items_start()
            .p(size(16.))
            .gap(size(20.))
            .rounded(size(16.))
            .bg(cx.look().window)
            .child(notes)
            .children(sql)
    }
}

impl Render for TableDesigner {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = v_flex()
            .size_full()
            .key_context(super::super::CONTEXT)
            .track_focus(&self.focus_handle);
        let connect = |cx: &mut Context<Self>| {
            ui::plain_button("connect", "Connect")
                .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
        };
        let Some(form) = self.form.clone() else {
            return view.child(match &self.reading {
                Reading::Offline => ui::empty(
                    Scene::Sleep,
                    "Not connected",
                    "This page needs its connection.",
                )
                .child(connect(cx))
                .into_any_element(),
                Reading::Failed(error) => {
                    ui::empty(Scene::Dive, "It can't be designed", error.clone()).into_any_element()
                }
                _ => v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new())
                    .into_any_element(),
            });
        };
        let offline = matches!(self.reading, Reading::Offline)
            .then(|| ui::banner_with("Saving needs the connection.", false, connect(cx), cx));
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
                        .child(resizable_panel().children(self.sheet.clone()))
                        .child(
                            resizable_panel().size(px(290.)).child(
                                div()
                                    .size_full()
                                    .p(size(12.))
                                    .child(self.outcome(&form, cx)),
                            ),
                        ),
                ),
            )
    }
}
