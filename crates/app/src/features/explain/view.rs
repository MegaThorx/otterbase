use std::{ops::Range, rc::Rc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    admin::{Plan, PlanNode, Tip},
    chart::Unit,
};
use uuid::Uuid;

use super::{
    Explained,
    diagram::{Camera, diagram, misjudged, weight_color},
    steps::steps,
};
use crate::{
    features::query,
    registry::{Document, DocumentEvent, Saved},
    ui,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Diagram,
    Table,
    Text,
    Raw,
}

const SHAPES: [(Shape, &str); 4] = [
    (Shape::Diagram, "Diagram"),
    (Shape::Table, "Steps"),
    (Shape::Text, "Text"),
    (Shape::Raw, "Raw"),
];

/// A tab with the plan of a statement.
pub struct PlanView {
    explained: Option<Rc<Explained>>,
    /// What came from the last start, even if it can't be read any more.
    saved: Saved,
    shape: Shape,
    pub(super) selected: Option<usize>,
    camera: Camera,
    text: Vec<SharedString>,
    raw: Vec<SharedString>,
    focus: FocusHandle,
}

pub fn rows(number: f64) -> String {
    match number {
        // An average of several loops.
        ..10. if number.fract() > 0.05 => format!("{number:.1}"),
        _ => ui::grouped(number.round().max(0.) as usize),
    }
}

pub fn milliseconds(time: f64) -> String {
    match time {
        10_000.0.. => format!("{:.1} s", time / 1000.),
        100.0.. => format!("{} ms", rows(time.round())),
        1.0.. => format!("{time:.1} ms"),
        _ => format!("{time:.3} ms"),
    }
}

fn lines(text: &str) -> Vec<SharedString> {
    text.lines().map(|line| line.to_owned().into()).collect()
}

impl EventEmitter<DocumentEvent> for PlanView {}

impl Document for PlanView {
    const KIND: &'static str = "plan";

    fn open(saved: Saved, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let explained = Explained::restore(&saved).map(Rc::new);
        let plan = explained.as_ref().map(|explained| &explained.plan);
        let heaviest = plan.and_then(|plan| {
            if !plan.has_numbers() {
                // The first one below the result.
                return plan.nodes.len().checked_sub(1).map(|last| last.min(1));
            }
            let steps = 0..plan.nodes.len();
            steps.max_by(|a, b| plan.share(*a).total_cmp(&plan.share(*b)))
        });
        Self {
            text: plan.map(|plan| lines(&plan.text)).unwrap_or_default(),
            raw: plan.map(|plan| lines(&plan.raw)).unwrap_or_default(),
            selected: heaviest,
            camera: Camera::default(),
            explained,
            saved,
            shape: Shape::Diagram,
            focus: cx.focus_handle(),
        }
    }

    fn save(&self, _: &App) -> Saved {
        self.saved.clone()
    }

    fn title(&self, _: &App) -> SharedString {
        let statement = self.explained.as_ref().map(|explained| {
            let line = query::one_line(&explained.statement);
            line.chars().take(24).collect::<String>()
        });
        match statement {
            Some(statement) => format!("Plan: {statement}").into(),
            None => "Plan".into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::Workflow
    }

    fn connection(&self) -> Option<Uuid> {
        self.saved.connection
    }
}

impl PlanView {
    #[cfg(test)]
    pub fn explained(&self) -> Option<&Explained> {
        self.explained.as_deref()
    }

    pub(super) fn plan(&self) -> Option<&Plan> {
        self.explained.as_ref().map(|explained| &explained.plan)
    }

    pub(super) fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = Some(ix);
        cx.notify();
    }

    fn bar(&self, explained: &Explained, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let plan = &explained.plan;
        let mut facts = Vec::new();
        if let Some(time) = plan.execution_time {
            facts.push(("Execution", milliseconds(time)));
        }
        if let Some(time) = plan.planning_time {
            facts.push(("Planning", milliseconds(time)));
        }
        if let Some(time) = plan.compile_time {
            facts.push(("Compilation", milliseconds(time)));
        }
        if let Some(root) = plan.root().filter(|_| !plan.analyzed && plan.has_numbers()) {
            facts.push(("Cost", rows(root.total_cost)));
            facts.push(("Rows expected", rows(root.estimated_rows)));
        }
        let theme = cx.theme();
        let selected = SHAPES.iter().position(|(shape, _)| *shape == self.shape);
        let (opened, copied) = (explained.statement.clone(), plan.text.clone());
        let connection = explained.connection;
        h_flex()
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_4()
            .border_b_1()
            .border_color(theme.border)
            .child(
                TabBar::new("shape")
                    .segmented()
                    .small()
                    .selected_index(selected.unwrap_or_default())
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.shape = SHAPES[*ix].0;
                        cx.notify();
                    }))
                    .children(SHAPES.map(|(_, name)| Tab::new().label(name))),
            )
            .children(facts.into_iter().map(|(name, value)| {
                h_flex()
                    .gap_1p5()
                    .text_sm()
                    .child(div().text_color(theme.muted_foreground).child(name))
                    .child(div().font_weight(FontWeight::MEDIUM).child(value))
            }))
            .when(!plan.analyzed, |this| {
                this.child(div().text_sm().text_color(theme.muted_foreground).child(
                    match plan.has_numbers() {
                        true => "Only estimated: it didn't run",
                        false => "The steps the database would take, from top to bottom",
                    },
                ))
            })
            .child(div().flex_1())
            .when(self.shape == Shape::Diagram, |this| {
                let zoom = |id: &'static str, icon, hint: &'static str, factor: Option<f32>| {
                    Button::new(id)
                        .icon(icon)
                        .small()
                        .ghost()
                        .tooltip(hint)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match factor {
                                Some(factor) => this.camera.zoom_by(factor),
                                None => this.camera.fit(),
                            }
                            cx.notify();
                        }))
                };
                this.child(
                    h_flex()
                        .child(zoom("out", IconName::ZoomOut, "Smaller", Some(0.8)))
                        .child(zoom("fit", IconName::Maximize, "Fit into the view", None))
                        .child(zoom("in", IconName::ZoomIn, "Larger", Some(1.25))),
                )
            })
            .child(
                Button::new("open")
                    .icon(IconName::SquarePen)
                    .small()
                    .ghost()
                    .tooltip("Open the statement in an editor")
                    .on_click(move |_, window, cx| {
                        query::open(&opened, Some(connection), window, cx);
                    }),
            )
            .child(ui::copy_button("copy", copied).tooltip("Copy the plan as text"))
    }

    fn tips(&self, explained: &Explained, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connection = explained.connection;
        let tips = explained.tips.iter().enumerate();
        let tips: Vec<_> = tips
            .map(|(ix, tip)| tip_row(ix, tip, connection, cx))
            .collect();
        let theme = cx.theme();
        v_flex()
            .id("tips")
            .flex_shrink_0()
            .max_h(px(230.))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(theme.border)
            .children(tips)
    }

    fn details(&self, plan: &Plan, ix: usize, cx: &App) -> Option<impl IntoElement + use<>> {
        let node = plan.nodes.get(ix)?;
        let theme = cx.theme();
        let share = plan.share(ix) * 100.;
        let of = if plan.analyzed { "time" } else { "cost" };
        let facts = facts(node, plan.blocks).into_iter().map(|(name, value)| {
            v_flex()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(name),
                )
                .child(div().text_sm().child(value))
        });
        Some(
            v_flex()
                .id("details")
                .w(px(300.))
                .h_full()
                .flex_shrink_0()
                .overflow_y_scroll()
                .border_l_1()
                .border_color(theme.border)
                .p_3()
                .gap_2p5()
                .child(
                    v_flex()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(node.kind.clone()),
                        )
                        .children(node.target.clone().map(|target| {
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(target)
                        })),
                )
                .when(plan.has_numbers(), |this| {
                    this.child(
                        div()
                            .text_sm()
                            .when_some(weight_color(plan.weight(ix), cx), |this, color| {
                                this.text_color(color)
                            })
                            .child(format!("{share:.0}% of the whole {of}")),
                    )
                })
                .children(
                    misjudged(node)
                        .map(|text| div().text_sm().text_color(theme.warning).child(text)),
                )
                .children(facts),
        )
    }
}

fn tip_row(
    ix: usize,
    tip: &Tip,
    connection: Uuid,
    cx: &mut Context<PlanView>,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let node = tip.node;
    h_flex()
        .id(("tip", ix))
        .px_3()
        .py_2()
        .gap_2p5()
        .items_start()
        .border_b_1()
        .border_color(theme.border.opacity(0.5))
        .hover(|this| this.bg(theme.list_hover))
        .on_click(cx.listener(move |this, _, _, cx| this.select(node, cx)))
        .child(
            Icon::new(IconName::Lightbulb)
                .small()
                .mt_0p5()
                .text_color(theme.warning),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(tip.title.clone()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(tip.why.clone()),
                )
                .children(tip.sql.clone().map(|sql| {
                    let opened = sql.clone();
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(ui::code_block(sql.clone().into(), cx)),
                        )
                        .child(ui::copy_button(("copy", ix), sql))
                        .child(
                            Button::new(("open", ix))
                                .icon(IconName::SquarePen)
                                .xsmall()
                                .ghost()
                                .tooltip("Open in editor")
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    query::open(&opened, Some(connection), window, cx);
                                }),
                        )
                })),
        )
}

/// Everything about a step, the most telling first.
fn facts(node: &PlanNode, blocks: &str) -> Vec<(String, String)> {
    let mut facts = Vec::new();
    let mut add = |name: &str, value: String| facts.push((name.to_owned(), value));
    if let Some(actual) = node.actual {
        add("Own time", milliseconds(actual.own_time));
        add("With the steps below", milliseconds(actual.time));
        add("Rows", rows(actual.rows));
        if actual.loops != 1. {
            add("Loops", rows(actual.loops));
            add("Rows of all loops", rows(actual.total_rows()));
        }
    }
    if let Some(index) = &node.index {
        add("Index", index.clone());
    }
    if !node.has_no_estimate {
        add("Rows expected", rows(node.estimated_rows));
    }
    if node.total_cost > 0. {
        add(
            "Cost",
            format!("{:.2} to {:.2}", node.startup_cost, node.total_cost),
        );
    }
    if let Some(condition) = &node.index_condition {
        add("Finds rows by", condition.clone());
    }
    if let Some(filter) = &node.filter {
        add("Keeps rows where", filter.clone());
    }
    if let Some(removed) = node.removed_rows.filter(|removed| *removed > 0.) {
        add("Rows thrown away", rows(removed));
    }
    if let Some(bytes) = node.spilled_bytes {
        add("Written to the disk", Unit::Bytes.exact(bytes));
    }
    if let Some(fetches) = node.heap_fetches {
        add("Rows looked up in the table", rows(fetches));
    }
    if let Some(buffers) = node.buffers.filter(|buffers| !buffers.is_empty()) {
        let parts = [
            (buffers.hit, "from the cache"),
            (buffers.read, "read"),
            (buffers.dirtied, "changed"),
            (buffers.written, "written"),
            (buffers.temp_read, "read from temporary files"),
            (buffers.temp_written, "written to temporary files"),
        ];
        let parts = parts.into_iter().filter(|(count, _)| *count > 0.);
        let parts: Vec<_> = parts
            .map(|(count, what)| format!("{} {what}", rows(count)))
            .collect();
        add(blocks, parts.join(", "));
    }
    facts.extend(node.details.iter().cloned());
    facts
}

fn text(lines: &[SharedString], cx: &mut Context<PlanView>, is_raw: bool) -> AnyElement {
    let list = cx.processor(move |this: &mut PlanView, range: Range<usize>, _, _| {
        let lines = if is_raw { &this.raw } else { &this.text };
        let lines = lines.get(range).unwrap_or_default().iter();
        lines
            .map(|line| div().whitespace_nowrap().child(line.clone()))
            .collect::<Vec<_>>()
    });
    uniform_list("text", lines.len(), list)
        .size_full()
        .p_3()
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item((0..lines.len()).max_by_key(|ix| lines[*ix].len()))
        .font_family(cx.theme().mono_font_family.clone())
        .text_sm()
        .into_any_element()
}

impl Focusable for PlanView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PlanView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = v_flex().size_full().track_focus(&self.focus);
        let Some(explained) = self.explained.clone() else {
            return view.child(
                div()
                    .p_6()
                    .text_color(cx.theme().muted_foreground)
                    .child("This plan was too large to keep. Explain the statement again."),
            );
        };
        let (plan, explained) = (&explained.plan, &explained);
        let content = match self.shape {
            Shape::Diagram => diagram(plan, self.selected, &mut self.camera, cx),
            Shape::Table => steps(plan, cx).into_any_element(),
            Shape::Text => text(&self.text, cx, false),
            Shape::Raw => text(&self.raw, cx, true),
        };
        let has_steps = matches!(self.shape, Shape::Diagram | Shape::Table);
        let selected = self.selected.filter(|_| has_steps);
        view.child(self.bar(explained, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(div().flex_1().min_w_0().h_full().child(content))
                    .children(selected.and_then(|ix| self.details(plan, ix, cx))),
            )
            .when(!explained.tips.is_empty(), |this| {
                this.child(self.tips(explained, cx))
            })
    }
}
