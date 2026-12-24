//! Shows a plan before it runs: its SQL, and what to know about it.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex,
        input::{Editor, EditorState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::ddl::{Plan, Warning};

use uuid::Uuid;

use super::runner::quote;
use crate::{state::State, ui};

/// More SQL than this is cut off, as nobody reads it.
const SHOWN: usize = 200_000;

pub struct Pane {
    editor: Entity<EditorState>,
    pub plan: Option<Rc<Plan>>,
    /// What stands there instead of SQL.
    message: SharedString,
    is_problem: bool,
    /// Whether all of the SQL can be seen.
    pub is_whole: bool,
    warnings: Vec<Shown>,
    height: Option<Pixels>,
}

struct Shown {
    level: Level,
    text: SharedString,
    /// The statement it is about.
    about: SharedString,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Danger,
    Warning,
    Note,
}

fn shown(plan: &Plan) -> Vec<Shown> {
    let mut all: Vec<Shown> = Vec::new();
    for step in &plan.steps {
        for warning in &step.warnings {
            let level = match warning {
                Warning::LosesData(_) => Level::Danger,
                Warning::MayFail(_)
                | Warning::Rewrites
                | Warning::Copies { .. }
                | Warning::OutsideTransaction => Level::Warning,
                Warning::Scans | Warning::BlocksWrites | Warning::Note(_) => Level::Note,
            };
            all.push(Shown {
                level,
                text: warning.to_string().into(),
                about: quote(&step.step.sql).into(),
            });
        }
    }
    let is_final = plan.steps.iter().all(|step| step.alone);
    let recreated = plan.recreated();
    if !is_final && !recreated.is_empty() {
        let names: Vec<_> = recreated.iter().map(|o| o.name.to_string()).collect();
        all.push(Shown {
            level: Level::Note,
            text: "Dropped and created again, with everything that belongs to it.".into(),
            about: names.join(", ").into(),
        });
    }
    all.sort_by_key(|warning| warning.level);
    // Goes for everything, and must not end up out of sight.
    if is_final && plan.can_stop_halfway() {
        let final_steps = Shown {
            level: Level::Warning,
            text: "Each step is final once it has run. If one fails, those before it stay.".into(),
            about: SharedString::default(),
        };
        all.insert(0, final_steps);
    }
    all
}

impl Pane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(false)
        });
        Self {
            editor,
            plan: None,
            message: SharedString::default(),
            is_problem: false,
            is_whole: true,
            warnings: Vec::new(),
            height: None,
        }
    }

    /// With a height of its own, for dialogs.
    pub fn height(mut self, height: Pixels) -> Self {
        self.height = Some(height);
        self
    }

    /// A plan to show, or why there is none.
    pub fn set(
        &mut self,
        plan: Result<Rc<Plan>, SharedString>,
        nothing: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_problem = plan.is_err();
        self.message = match &plan {
            Err(problem) => problem.clone(),
            Ok(plan) if plan.is_empty() => nothing.into(),
            Ok(_) => SharedString::default(),
        };
        self.plan = plan.ok().filter(|plan| !plan.is_empty());
        self.warnings = self.plan.as_deref().map(shown).unwrap_or_default();
        let sql = self.plan.as_ref().map(|plan| plan.to_string());
        let mut sql = sql.unwrap_or_default();
        self.is_whole = sql.len() <= SHOWN;
        if !self.is_whole {
            sql.truncate(sql.floor_char_boundary(SHOWN));
            sql += "\n…";
        }
        if self.editor.read(cx).value() != sql {
            self.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
        }
        cx.notify();
    }

    /// What it says besides the SQL.
    #[cfg(test)]
    pub fn notices(&self) -> Vec<SharedString> {
        self.warnings.iter().map(|w| w.text.clone()).collect()
    }

    /// Whether to ask once more before it runs.
    pub fn is_serious(&self) -> bool {
        let plan = self.plan.as_ref();
        let mut warnings = plan
            .iter()
            .flat_map(|plan| &plan.steps)
            .flat_map(|s| &s.warnings);
        warnings.any(Warning::is_serious)
    }
}

impl Render for Pane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let body = v_flex()
            .size_full()
            .when_some(self.height, |body, height| body.h(height));
        if self.plan.is_none() {
            return body
                .px_3()
                .py_2()
                .text_sm()
                .when(!self.is_problem, |body| body.text_color(muted))
                .children(self.message.lines().map(|line| {
                    let icon = Icon::new(IconName::TriangleAlert).small();
                    h_flex()
                        .gap_2()
                        .when(self.is_problem, |row| {
                            row.child(icon.text_color(theme.warning))
                        })
                        .child(div().min_w_0().child(line.to_owned()))
                }));
        }
        let warnings = self.warnings.iter().enumerate().map(|(ix, warning)| {
            let (icon, color) = match warning.level {
                Level::Danger => (IconName::TriangleAlert, theme.danger),
                Level::Warning => (IconName::TriangleAlert, theme.warning),
                Level::Note => (IconName::Info, muted),
            };
            h_flex()
                .id(("warning", ix))
                .gap_2()
                .items_start()
                .child(Icon::new(icon).xsmall().mt_1().text_color(color))
                .child(div().flex_shrink_0().child(warning.text.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(muted)
                        .child(warning.about.clone()),
                )
        });
        let warnings: Vec<_> = warnings.collect();
        body.when(!warnings.is_empty(), |body| {
            body.child(
                v_flex()
                    .id("warnings")
                    .flex_shrink_0()
                    .max_h(px(110.))
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .text_sm()
                    .border_b_1()
                    .border_color(theme.border)
                    .children(warnings),
            )
        })
        .child(
            div().flex_1().min_h_0().child(
                Editor::new(&self.editor)
                    .readonly(true)
                    .bordered(false)
                    .h(relative(1.))
                    .aria_label("SQL"),
            ),
        )
    }
}

/// Shows a plan with its warnings, and runs `yes` if the user agrees.
pub fn review(
    title: String,
    ok: &'static str,
    connection: Option<Uuid>,
    plan: Rc<Plan>,
    window: &mut Window,
    cx: &mut App,
    yes: impl Fn(bool, &mut App) + 'static,
) {
    let environment = connection.and_then(|id| {
        let connections = State::global(cx).connections.read(cx);
        Some(connections.profile(id)?.environment)
    });
    let pane = with_plan(plan, window, cx);
    let yes = Rc::new(yes);
    window.open_dialog(cx, move |dialog, _, cx| {
        let (yes, shown) = (yes.clone(), pane.clone());
        dialog
            .title(title.clone())
            .w(px(760.))
            .child(
                v_flex()
                    .gap_2()
                    .children(
                        environment
                            .and_then(|environment| ui::environment_tag(environment, cx))
                            .map(|tag| h_flex().child(tag)),
                    )
                    .child(framed(&pane, cx)),
            )
            .footer(ui::dialog_footer(ok))
            .on_ok(move |_, _, cx| {
                yes(shown.read(cx).is_whole, cx);
                true
            })
    });
}

/// Shows a plan only to read it.
pub fn look_at(title: &'static str, plan: Plan, window: &mut Window, cx: &mut App) {
    let pane = with_plan(Rc::new(plan), window, cx);
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog.title(title).w(px(760.)).child(framed(&pane, cx))
    });
}

fn with_plan(plan: Rc<Plan>, window: &mut Window, cx: &mut App) -> Entity<Pane> {
    cx.new(|cx| {
        let mut pane = Pane::new(window, cx).height(px(360.));
        pane.set(Ok(plan), "Nothing that can be seen here.", window, cx);
        pane
    })
}

pub fn framed(pane: &Entity<Pane>, cx: &App) -> Div {
    frame(cx).child(pane.clone())
}

pub fn frame(cx: &App) -> Div {
    div()
        .border_1()
        .border_color(cx.theme().border)
        .rounded(cx.theme().radius)
        .overflow_hidden()
}
