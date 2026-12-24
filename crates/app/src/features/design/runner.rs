//! Runs plans, and says what came of it. Everything this feature changes on a
//! server goes through here.

use std::{cell::RefCell, collections::BTreeSet, rc::Rc, sync::Arc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    QueryError,
    catalog::{Catalog, Introspect, ObjectKind, Schemas},
    ddl::{Apply, ApplyError, ApplyEvent, Baseline, Plan, apply},
};
use uuid::Uuid;

use crate::{features::query::one_line, guard, state::State};

/// How much of a statement is quoted.
const QUOTED: usize = 90;

pub struct Work {
    pub connection: Uuid,
    pub plan: Plan,
    /// What it was made for. Nothing runs if the server has something else.
    pub baseline: Option<Baseline>,
    /// Whether the user has just had all of the SQL before them.
    pub seen: bool,
}

pub enum RunnerEvent {
    Done,
    /// Nothing has run, because somebody else was faster.
    Changed(Arc<Catalog>),
    Failed(Rc<Failure>),
}

pub struct Failure {
    /// The statement that failed, as it was sent.
    pub sql: Option<String>,
    pub error: QueryError,
    /// Whether some of it is final. Then the plan doesn't fit any longer.
    pub partly: bool,
    /// How many of the first steps are final.
    pub applied: usize,
}

#[derive(Default)]
enum State_ {
    #[default]
    Idle,
    Running {
        step: usize,
        total: usize,
        /// The task ends with the runner, the plan doesn't.
        _work: Task<()>,
    },
    Failed(SharedString),
}

#[derive(Default)]
pub struct Runner {
    state: State_,
    running: Rc<RefCell<Option<Apply>>>,
}

impl EventEmitter<RunnerEvent> for Runner {}

impl Runner {
    pub fn is_running(&self) -> bool {
        matches!(self.state, State_::Running { .. })
    }

    pub fn error(&self) -> Option<&SharedString> {
        match &self.state {
            State_::Failed(error) => Some(error),
            _ => None,
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if !self.is_running() {
            self.state = State_::Idle;
            cx.notify();
        }
    }

    pub fn fail(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.state = State_::Failed(text.into());
        cx.notify();
    }

    pub fn start(&mut self, work: Work, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let total = work.plan.steps.len();
        let running = self.running.clone();
        let task = cx.spawn(async move |this, cx| {
            let Work {
                connection,
                plan,
                baseline,
                seen,
            } = work;
            let sql = plan.to_string();
            let allowed = cx.update(|cx| match seen {
                true => guard::allows_seen(connection, &sql, cx),
                false => guard::allows(connection, &sql, cx),
            });
            if !allowed.await {
                let _ = this.update(cx, |this, cx| {
                    this.state = State_::Idle;
                    cx.notify();
                });
                return;
            }
            let connections = cx.update(|cx| State::global(cx).connections.clone());
            let opened = connections.update(cx, |connections, cx| connections.open(connection, cx));
            let open = match opened.recv().await {
                Ok(Ok(open)) => open,
                Ok(Err(error)) => {
                    let text = format!("{}\nNothing was changed.", error.message);
                    let _ = this.update(cx, |this, cx| this.fail(text, cx));
                    return;
                }
                Err(_) => {
                    let text = "Connecting was stopped. Nothing was changed.";
                    let _ = this.update(cx, |this, cx| this.fail(text, cx));
                    return;
                }
            };
            let work = apply(&open, plan.clone(), baseline);
            let events = work.events();
            *running.borrow_mut() = Some(work);
            let mut result = None;
            while let Ok(event) = events.recv().await {
                match event {
                    ApplyEvent::Step(now) => {
                        let _ = this.update(cx, |this, cx| {
                            if let State_::Running { step, .. } = &mut this.state {
                                *step = now + 1;
                                cx.notify();
                            }
                        });
                    }
                    ApplyEvent::Done(done) => result = Some(done),
                }
            }
            running.borrow_mut().take();
            let applied = match &result {
                Some(Ok(_)) => plan.steps.len(),
                Some(Err(ApplyError::Failed {
                    applied, uncertain, ..
                })) => {
                    if *uncertain {
                        plan.steps.len()
                    } else {
                        *applied
                    }
                }
                Some(Err(_)) => 0,
                None => plan.steps.len(),
            };
            if plan.count(applied) > 0 {
                cx.update(|cx| refresh(connection, &plan, cx));
            }
            let _ = this.update(cx, |this, cx| this.finished(&plan, result, cx));
        });
        self.state = State_::Running {
            step: 0,
            total,
            _work: task,
        };
        cx.notify();
    }

    fn finished(
        &mut self,
        plan: &Plan,
        result: Option<Result<otterbase_core::ddl::Applied, ApplyError>>,
        cx: &mut Context<Self>,
    ) {
        self.state = State_::Idle;
        let error = match result {
            Some(Ok(_)) => return self.done(RunnerEvent::Done, cx),
            Some(Err(ApplyError::Changed(now))) => {
                return self.done(RunnerEvent::Changed(now), cx);
            }
            Some(Err(error)) => error,
            None => ApplyError::Failed {
                applied: 0,
                step: None,
                error: QueryError::new("The connection was closed.").into(),
                uncertain: true,
                restored: None,
            },
        };
        let text = explain(plan, &error);
        self.state = State_::Failed(text.into());
        if let ApplyError::Failed {
            applied,
            step,
            error,
            uncertain,
            ..
        } = error
        {
            let sql = step.and_then(|step| Some(plan.steps.get(step)?.step.sql.clone()));
            let failure = Failure {
                sql,
                error: *error,
                partly: plan.count(applied) > 0 || uncertain,
                applied,
            };
            cx.emit(RunnerEvent::Failed(Rc::new(failure)));
        }
        cx.notify();
    }

    fn done(&mut self, event: RunnerEvent, cx: &mut Context<Self>) {
        cx.emit(event);
        cx.notify();
    }

    fn stop(&mut self, _: &mut Context<Self>) {
        if let Some(apply) = &*self.running.borrow() {
            apply.cancel();
        }
    }
}

/// What went wrong, and what is there now.
fn explain(plan: &Plan, error: &ApplyError) -> String {
    let ApplyError::Failed {
        applied,
        step,
        error,
        uncertain,
        restored,
    } = error
    else {
        return format!("{error}\nNothing was changed.");
    };
    let mut text = error.message.clone();
    if let Some(step) = step.and_then(|step| plan.steps.get(step))
        && plan.steps.len() > 1
    {
        text += &format!("\nThis failed: {}", quote(&step.step.sql));
    }
    let rescue = step.and_then(|step| plan.steps.get(step)?.rescue.as_ref());
    match (restored, rescue) {
        (Some(Ok(())), _) => text += "\nWhat had to go for it was put back.",
        (Some(Err(error)), Some(rescue)) => {
            text += &format!(
                "\nWhat had to go for it couldn't be put back: {}\nIt {} until you run \
                 this:\n{}",
                error.message,
                if *uncertain { "may be gone" } else { "is gone" },
                rescue.sql.join(";\n")
            );
        }
        _ => {}
    }
    let done = plan.steps[..*applied].iter();
    let done: Vec<_> = done
        .filter(|step| !step.session)
        .map(|step| format!("\n• {}", quote(&step.step.sql)))
        .collect();
    let rest = match (uncertain, done.len()) {
        (true, 0) => {
            "\nThe connection broke at a moment when the server may have finished this or not. \
             Refresh to see what is there."
        }
        (true, _) => {
            "\nThe connection broke at a moment when the server may have finished the rest or \
             not. Refresh to see what is there."
        }
        (false, 0) => "\nNothing was changed.",
        (false, _) => "\nThe rest was not changed.",
    };
    if !done.is_empty() {
        text += "\nThis is done and stays:";
        done.iter().for_each(|line| text += line);
    }
    text + rest
}

pub fn quote(sql: &str) -> String {
    let line = one_line(sql);
    match line.char_indices().nth(QUOTED) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_string(),
    }
}

/// Reads again what a plan has changed.
fn refresh(connection: Uuid, plan: &Plan, cx: &mut App) {
    let mut schemas = BTreeSet::new();
    let (mut server, mut list) = (false, false);
    for step in &plan.steps {
        let object = &step.step.object;
        match object.kind {
            ObjectKind::Schema => list = true,
            // An extension brings objects along, who knows where.
            ObjectKind::Extension => (server, list) = (true, true),
            kind if kind.is_in_schema() || kind.is_part() => {}
            _ => server = true,
        }
        if !object.name.schema.is_empty() {
            schemas.insert(object.name.schema.clone());
        }
    }
    let catalogs = State::global(cx).catalogs.clone();
    catalogs.update(cx, |catalogs, cx| {
        let known = catalogs.catalog(connection).unwrap_or_default();
        if list {
            let what = Introspect::default();
            catalogs.read(connection, what, cx);
        }
        if server {
            // Its schemas may be new, so all that are known are read.
            let loaded = known.schemas.iter().filter(|s| s.loaded && !s.system);
            schemas.extend(loaded.map(|schema| schema.name.clone()));
            let what = Introspect {
                server_objects: true,
                ..Introspect::default()
            };
            catalogs.read(connection, what, cx);
        }
        if !schemas.is_empty() {
            let what = Introspect {
                schemas: Schemas::Named(schemas.into_iter().collect()),
                ..Introspect::default()
            };
            catalogs.read(connection, what, cx);
        }
    });
}

impl Render for Runner {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let line = h_flex().w_full().gap_2().text_sm();
        match &self.state {
            State_::Idle => div(),
            State_::Running { step, total, .. } => {
                let text = match (step, total) {
                    (0, _) => "Preparing…".to_owned(),
                    (_, 1) => "Running…".to_owned(),
                    (step, total) => format!("Step {step} of {total}…"),
                };
                line.items_center()
                    .child(Spinner::new().small())
                    .child(div().flex_1().child(text))
                    .child(
                        Button::new("stop")
                            .label("Stop")
                            .xsmall()
                            .outline()
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                    )
            }
            State_::Failed(error) => line
                .items_start()
                .child(
                    Icon::new(IconName::CircleX)
                        .small()
                        .mt_0p5()
                        .text_color(theme.danger),
                )
                .child(
                    v_flex()
                        .id("failure")
                        .flex_1()
                        .min_w_0()
                        .max_h(px(150.))
                        .overflow_y_scroll()
                        .children(error.lines().map(|line| div().child(line.to_owned()))),
                )
                .child(
                    Button::new("dismiss")
                        .icon(IconName::X)
                        .xsmall()
                        .ghost()
                        .accessibility_label("Close")
                        .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
                ),
        }
    }
}

#[cfg(test)]
mod tests {
    use otterbase_core::{
        QueryError,
        catalog::ObjectRef,
        ddl::{ApplyError, Plan, PlanStep, Rescue},
    };

    use super::explain;

    #[test]
    fn a_failure_says_what_stays() {
        let step = |sql: &str| PlanStep::new(ObjectRef::schema("a"), sql);
        let plan = Plan {
            steps: vec![
                step("create one"),
                step("create two"),
                step("create\n  three"),
            ],
            delimiter: None,
        };
        let failed = |applied, step, uncertain| {
            let error = QueryError::new("No.").into();
            explain(
                &plan,
                &ApplyError::Failed {
                    applied,
                    step,
                    error,
                    uncertain,
                    restored: None,
                },
            )
        };
        assert_eq!(
            failed(0, Some(2), false),
            "No.\nThis failed: create three\nNothing was changed."
        );
        assert_eq!(
            failed(1, Some(1), false),
            "No.\nThis failed: create two\nThis is done and stays:\n• create one\nThe rest was \
             not changed."
        );
        assert!(failed(0, None, true).contains("may have finished"));

        let mut plan = plan;
        plan.steps[0].session = true;
        plan.steps[2].rescue = Some(Rescue {
            steps: 1,
            sql: vec!["create old".into()],
        });
        let failed = |applied, restored| {
            let error = ApplyError::Failed {
                applied,
                step: Some(2),
                error: QueryError::new("No.").into(),
                uncertain: false,
                restored: Some(restored),
            };
            explain(&plan, &error)
        };
        assert_eq!(
            failed(1, Ok(())),
            "No.\nThis failed: create three\nWhat had to go for it was put back.\nNothing was \
             changed."
        );
        let text = failed(2, Err(QueryError::new("Gone.")));
        assert_eq!(
            text,
            "No.\nThis failed: create three\nWhat had to go for it couldn't be put back: \
             Gone.\nIt is gone until you run this:\ncreate old\nThis is done and stays:\n\
             • create two\nThe rest was not changed."
        );
    }
}
