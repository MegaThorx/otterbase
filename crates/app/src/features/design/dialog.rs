//! A dialog with a form, the SQL it leads to, and a button that runs it.

use std::rc::Rc;

use gpui_kit::{
    component::{
        Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogClose, DialogFooter},
        h_flex, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Environment,
    ddl::{Baseline, Plan},
};
use uuid::Uuid;

use super::{
    form::{Field, Form, FormChanged},
    pane::{Pane, framed},
    runner::{Runner, RunnerEvent, Work},
};
use crate::{state::State, ui};

/// Why there can't be a plan yet, or the plan.
type Make<M> = Rc<dyn Fn(&M) -> Result<Plan, String>>;
type Done<M> = Rc<dyn Fn(&M, &mut Window, &mut App)>;

pub struct Ask<M: 'static> {
    pub title: SharedString,
    /// What the button says.
    pub ok: &'static str,
    /// Whether the button should look dangerous.
    pub danger: bool,
    pub connection: Uuid,
    pub model: M,
    pub fields: fn(&M) -> Vec<Field<M>>,
    pub make: Make<M>,
    pub baseline: Option<Baseline>,
    /// The field to start in, if not the first one.
    pub focus: Option<&'static str>,
    pub done: Done<M>,
}

struct Asked<M: 'static> {
    ask: Ask<()>,
    form: Entity<Form<M>>,
    make: Make<M>,
    done: Done<M>,
    pane: Entity<Pane>,
    runner: Entity<Runner>,
    id: Option<gpui_kit::component::dialog::DialogId>,
    /// The form doesn't fit what the server has any longer.
    is_over: bool,
}

pub fn ask<M: 'static>(ask: Ask<M>, window: &mut Window, cx: &mut App) {
    let (title, focus) = (ask.title.clone(), ask.focus);
    let asked = cx.new(|cx| {
        let form = cx.new(|cx| Form::new(ask.model, ask.fields, window, cx));
        let runner = cx.new(|_| Runner::default());
        cx.subscribe_in(
            &form,
            window,
            |this: &mut Asked<M>, _, _: &FormChanged, window, cx| {
                this.look(window, cx);
            },
        )
        .detach();
        cx.subscribe_in(&runner, window, |this, _, event, window, cx| {
            this.ran(event, window, cx);
        })
        .detach();
        cx.observe(&runner, |this: &mut Asked<M>, runner, cx| {
            let running = runner.read(cx).is_running();
            this.form.update(cx, |form, cx| form.lock(running, cx));
            cx.notify();
        })
        .detach();
        let mut asked = Asked {
            ask: Ask {
                title: ask.title,
                ok: ask.ok,
                danger: ask.danger,
                connection: ask.connection,
                model: (),
                fields: |()| Vec::new(),
                make: Rc::new(|()| Ok(Plan::default())),
                baseline: ask.baseline,
                focus: None,
                done: Rc::new(|(), _, _| {}),
            },
            form,
            make: ask.make,
            done: ask.done,
            pane: cx.new(|cx| Pane::new(window, cx).height(px(190.))),
            runner,
            id: None,
            is_over: false,
        };
        asked.look(window, cx);
        asked
    });
    let shown = asked.clone();
    let id = window.open_dialog(cx, move |dialog, _, cx| {
        let this = shown.read(cx);
        let busy = this.runner.read(cx).is_running();
        let ready = !busy && !this.is_over && this.pane.read(cx).plan.is_some();
        let (run, on_ok) = (shown.clone(), shown.clone());
        let button = Button::new("ok")
            .label(this.ask.ok)
            .w_full()
            .disabled(!ready)
            .map(|button| match this.ask.danger {
                true => button.danger(),
                false => button.primary(),
            })
            .on_click(move |_, _, cx| run.update(cx, |this, cx| this.run(cx)));
        dialog
            .title(title.clone())
            .w(px(640.))
            .overlay_closable(false)
            .child(shown.clone())
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                    .child(div().flex_1().child(button)),
            )
            .on_ok(move |_, _, cx| {
                on_ok.update(cx, |this, cx| this.run(cx));
                // It closes once everything has worked.
                false
            })
    });
    asked.update(cx, |asked, _| asked.id = Some(id));
    let form = asked.read(cx).form.clone();
    form.update(cx, |form, cx| match focus {
        Some(field) => form.focus(field, window, cx),
        None => form.focus_first(window, cx),
    });
    ui::hold_focus(window, cx);
}

impl<M: 'static> Asked<M> {
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let plan = (self.make)(&self.form.read(cx).model);
        let plan = plan.map(Rc::new).map_err(SharedString::from);
        self.pane.update(cx, |pane, cx| {
            pane.set(plan, "There is nothing to change yet.", window, cx);
        });
        self.runner.update(cx, Runner::clear);
        cx.notify();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let pane = self.pane.read(cx);
        let (Some(plan), false) = (pane.plan.clone(), self.is_over) else {
            return;
        };
        let work = Work {
            connection: self.ask.connection,
            plan: (*plan).clone(),
            baseline: self.ask.baseline.clone(),
            seen: pane.is_whole,
        };
        self.runner.update(cx, |runner, cx| runner.start(work, cx));
    }

    fn ran(&mut self, event: &RunnerEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            RunnerEvent::Done => {
                if let Some(id) = self.id {
                    window.close_dialog_by_id(id, cx);
                }
                let (done, form) = (self.done.clone(), self.form.clone());
                window.defer(cx, move |window, cx| {
                    form.update(cx, |form, cx| done(&form.model, window, cx));
                });
            }
            RunnerEvent::Changed(_) => {
                self.is_over = true;
                self.runner.update(cx, |runner, cx| {
                    let text = "Somebody else has changed this since you opened it. Nothing was \
                                changed. Close this and try again to see what is there now.";
                    runner.fail(text, cx);
                });
            }
            RunnerEvent::Failed(failure) => self.is_over = failure.partly,
        }
        cx.notify();
    }
}

impl<M: 'static> Render for Asked<M> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let connections = State::global(cx).connections.read(cx);
        let environment = connections
            .profile(self.ask.connection)
            .map_or(Environment::default(), |profile| profile.environment);
        v_flex()
            .gap_3()
            .children(ui::environment_tag(environment).map(|tag| h_flex().child(tag)))
            .child(
                div()
                    .id("fields")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .child(self.form.clone()),
            )
            .child(framed(&self.pane, cx))
            .child(self.runner.clone())
    }
}
