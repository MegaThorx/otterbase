use super::{Reading, Sheet, TableDesigner, fields::Model};
use crate::{features::design::form::Form, ui};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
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
        let tool = |id: &'static str, icon: IconName, title: &'static str| {
            Button::new(id)
                .icon(icon)
                .small()
                .ghost()
                .tooltip(title)
                .accessibility_label(title)
        };
        h_flex()
            .flex_shrink_0()
            .h_10()
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(tabs)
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
                        .child(resizable_panel().children(self.sheet.clone()))
                        .child(resizable_panel().size(px(230.)).child(self.sql(&form, cx))),
                ),
            )
    }
}
