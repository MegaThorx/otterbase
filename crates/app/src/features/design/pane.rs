//! Shows a plan before it runs: its SQL, and what to know about it.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        Icon, h_flex,
        input::{Editor, EditorState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Environment,
    ddl::{Plan, Warning},
};
use uuid::Uuid;

use super::runner::quote;
use crate::{
    state::State,
    ui::{self, ActiveLook as _, Letters as _, NoteKind, size},
};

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

/// A note with more about it in a second line.
pub fn note(
    kind: NoteKind,
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    cx: &App,
) -> Div {
    let look = *cx.look();
    let (icon, color) = match kind {
        NoteKind::Info => (IconName::Info, look.info),
        NoteKind::Warning => (IconName::TriangleAlert, look.warning),
        NoteKind::Danger => (IconName::CircleAlert, look.danger),
        NoteKind::Good => (IconName::CircleCheck, look.success),
    };
    let text = text.into();
    h_flex()
        .flex_shrink_0()
        .items_start()
        .px(size(12.))
        .py(size(10.))
        .gap(size(10.))
        .rounded(size(12.))
        .bg(look.window)
        .text_color(look.text)
        .body()
        .child(
            Icon::new(icon)
                .size(size(16.))
                .mt(size(2.))
                .flex_shrink_0()
                .text_color(color),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(title.into())
                .when(!text.is_empty(), |note| {
                    note.child(
                        div()
                            .truncate()
                            .small_text()
                            .text_color(look.quiet)
                            .child(text),
                    )
                }),
        )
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

/// SQL to read, in its colors. It needs a height.
pub fn sql_block(editor: &Entity<EditorState>, cx: &App) -> Div {
    div()
        .rounded(size(12.))
        .overflow_hidden()
        .bg(cx.look().field)
        .py(size(6.))
        .child(
            Editor::new(editor)
                .readonly(true)
                .bordered(false)
                .bg(cx.look().field)
                .h(relative(1.))
                .aria_label("SQL"),
        )
}

fn loses_data(warnings: &[Shown]) -> bool {
    warnings.iter().any(|it| it.level == Level::Danger)
}

fn builds_index(sql: &str) -> bool {
    let words = sql.split_whitespace().take(3).map(str::to_lowercase);
    let words: Vec<_> = words.collect();
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    matches!(
        *words,
        ["create", "index", _] | ["create", "unique", "index"]
    )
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

    pub fn has_plan(&self) -> bool {
        self.plan.is_some()
    }

    /// Whether it builds an index of a table that is there.
    pub fn has_indexes(&self) -> bool {
        let mut steps = self.plan.iter().flat_map(|plan| &plan.steps);
        steps.any(|step| builds_index(&step.step.sql))
    }

    /// What to know about the plan, or why there is none.
    pub fn notes(&self, cx: &App) -> Vec<AnyElement> {
        if self.plan.is_none() {
            let lines = self.message.lines().map(|line| {
                let line = line.to_owned();
                match self.is_problem {
                    true => note(NoteKind::Warning, line, "", cx).into_any_element(),
                    false => div()
                        .body()
                        .text_color(cx.look().quiet)
                        .child(line)
                        .into_any_element(),
                }
            });
            return lines.collect();
        }
        let warnings = self.warnings.iter().map(|warning| {
            let kind = match warning.level {
                Level::Danger => NoteKind::Danger,
                Level::Warning => NoteKind::Warning,
                Level::Note => NoteKind::Info,
            };
            note(kind, warning.text.clone(), warning.about.clone(), cx).into_any_element()
        });
        warnings.collect()
    }

    /// The SQL alone.
    pub fn sql(&self, cx: &App) -> Div {
        sql_block(&self.editor, cx)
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

    /// Whether something is gone for good after it.
    pub fn loses_data(&self) -> bool {
        loses_data(&self.warnings)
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
        let body = v_flex()
            .size_full()
            .gap(size(10.))
            .when_some(self.height, |body, height| body.h(height));
        let notes = self.notes(cx);
        body.when(!notes.is_empty(), |body| {
            body.child(
                v_flex()
                    .id("warnings")
                    .flex_shrink_0()
                    .max_h(relative(0.5))
                    .overflow_y_scroll()
                    .gap(size(6.))
                    .children(notes),
            )
        })
        .when(self.plan.is_some(), |body| {
            body.child(self.sql(cx).flex_1().min_h_0())
        })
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
    let is_danger = pane.read(cx).loses_data() || environment == Some(Environment::Production);
    let yes = Rc::new(yes);
    ui::open_dialog(window, cx, move |dialog, _, cx| {
        let (yes, shown) = (yes.clone(), pane.clone());
        dialog
            .title(title.clone())
            .w(px(680.))
            .child(
                v_flex()
                    .gap(size(12.))
                    .children(
                        environment
                            .and_then(|environment| ui::environment_tag(environment, cx))
                            .map(|tag| h_flex().child(tag)),
                    )
                    .child(pane.clone()),
            )
            .footer(match is_danger {
                true => ui::danger_footer("ok", ok),
                false => ui::dialog_footer(ok),
            })
            .on_ok(move |_, _, cx| {
                yes(shown.read(cx).is_whole, cx);
                true
            })
    });
}

/// Shows a plan only to read it.
pub fn look_at(title: &'static str, plan: Plan, window: &mut Window, cx: &mut App) {
    let pane = with_plan(Rc::new(plan), window, cx);
    ui::open_dialog(window, cx, move |dialog, _, _| {
        dialog.title(title).w(px(680.)).child(pane.clone())
    });
}

fn with_plan(plan: Rc<Plan>, window: &mut Window, cx: &mut App) -> Entity<Pane> {
    cx.new(|cx| {
        let mut pane = Pane::new(window, cx);
        pane.set(Ok(plan), "Nothing that can be seen here.", window, cx);
        // As high as it has to be, so that nothing is empty.
        let lines = pane.editor.read(cx).value().lines().count();
        let height = 62. + 22. * lines as f32 + 66. * pane.warnings.len().min(3) as f32;
        pane.height(px(height.clamp(120., 380.)))
    })
}

/// Around a text that is edited in a dialog.
pub fn frame(cx: &App) -> Div {
    div()
        .border_1()
        .border_color(cx.look().line)
        .rounded(size(10.))
        .bg(cx.look().field)
        .overflow_hidden()
}

#[cfg(test)]
mod tests {
    use otterbase_core::{
        catalog::ObjectRef,
        ddl::{Plan, PlanStep, Warning},
    };

    use super::{builds_index, loses_data, shown};

    #[test]
    fn knows_when_values_are_lost() {
        let plan = |warnings| Plan {
            steps: vec![PlanStep {
                warnings,
                ..PlanStep::new(ObjectRef::schema("a"), "alter")
            }],
            delimiter: None,
        };
        let lost = Warning::LosesData("The values are lost.".into());
        assert!(loses_data(&shown(&plan(vec![Warning::Scans, lost]))));
        assert!(!loses_data(&shown(&plan(vec![Warning::Rewrites]))));
        assert!(!loses_data(&shown(&plan(Vec::new()))));
    }

    #[test]
    fn finds_statements_that_build_an_index() {
        assert!(builds_index("CREATE INDEX a ON b (c)"));
        assert!(builds_index("create unique index concurrently a on b (c)"));
        assert!(!builds_index("CREATE TABLE index (a int)"));
        assert!(!builds_index("DROP INDEX a"));
    }
}
