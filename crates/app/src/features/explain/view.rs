use std::{ops::Range, rc::Rc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, button::ButtonVariants as _, h_flex, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    admin::{Plan, PlanNode, Tip, Weight},
    chart::Unit,
};
use uuid::Uuid;

use super::{
    Explained,
    diagram::{Camera, diagram, misjudged},
    steps::steps,
};
use crate::{
    features::query,
    registry::{Document, DocumentEvent, Saved},
    ui::{
        self, ActiveLook as _, Letters as _, NoteKind, Scene,
        diagram::{Zoom, zoom_buttons},
        menus::{self, Entry},
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Diagram,
    Table,
    Text,
    Raw,
}

/// What the server sent itself is rarely wanted, so it is behind the “…”.
const SHAPES: [(Shape, &str); 3] = [
    (Shape::Diagram, "Diagram"),
    (Shape::Table, "Steps"),
    (Shape::Text, "Text"),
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
        let shape = SHAPES.iter().position(|(shape, _)| *shape == self.shape);
        let this = cx.weak_entity();
        let pick = this.clone();
        let statement = explained.statement.clone();
        let connection = explained.connection;
        ui::bar()
            .child(
                div()
                    .min_w(ui::size(120.))
                    .truncate()
                    .part_title()
                    .child(format!("Plan of “{}”", query::one_line(&statement))),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .body()
                    .text_color(cx.look().quiet)
                    .child(summary(&explained.plan)),
            )
            .child(ui::gap())
            .child(ui::segments(
                "shape",
                SHAPES.map(|(_, name)| name),
                shape,
                move |ix, _, cx| {
                    let _ = pick.update(cx, |this, cx| this.show(SHAPES[ix].0, cx));
                },
            ))
            .child(menus::more_button(
                "more",
                move |_, cx| {
                    let entries = this.update(cx, |this, cx| this.more(cx));
                    entries.unwrap_or_default()
                },
                cx,
            ))
            .child(
                ui::plain_button("open", "Open the statement")
                    .tooltip("In an editor, where it can be explained again")
                    .on_click(move |_, window, cx| {
                        query::open(&statement, Some(connection), window, cx);
                    }),
            )
    }

    fn show(&mut self, shape: Shape, cx: &mut Context<Self>) {
        self.shape = shape;
        cx.notify();
    }

    fn more(&self, cx: &mut Context<Self>) -> Vec<Entry> {
        let this = cx.weak_entity();
        let is_raw = self.shape == Shape::Raw;
        let raw = Entry::new("Show what the server sent", "1 raw", move |_, cx| {
            let shape = if is_raw { Shape::Diagram } else { Shape::Raw };
            let _ = this.update(cx, |this, cx| this.show(shape, cx));
        });
        let text = self.plan().map(|plan| plan.text.clone());
        let copy = text.map(|text| {
            Entry::new("Copy the plan as text", "2 copy", move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            })
        });
        std::iter::once(raw.checked(is_raw)).chain(copy).collect()
    }

    fn zoom_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let run = move |zoom: Zoom, _: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                match zoom {
                    Zoom::Out => this.camera.zoom_by(0.8),
                    Zoom::Full => this.camera.full(),
                    Zoom::In => this.camera.zoom_by(1.25),
                    Zoom::Fit => this.camera.fit(),
                }
                cx.notify();
            });
        };
        zoom_buttons(self.camera.scale(), run, cx)
    }

    fn tips(&self, explained: &Explained, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connection = explained.connection;
        let tips = explained.tips.iter().enumerate();
        let tips: Vec<_> = tips
            .map(|(ix, tip)| tip_row(ix, tip, connection, cx))
            .collect();
        v_flex()
            .id("tips")
            .flex_shrink_0()
            .max_h(px(230.))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(cx.look().line)
            .children(tips)
    }

    fn details(&self, plan: &Plan, ix: usize, cx: &App) -> Option<impl IntoElement + use<>> {
        let node = plan.nodes.get(ix)?;
        let look = cx.look();
        let of = if plan.analyzed { "time" } else { "cost" };
        let share = format!("{:.0} % of the {of}", plan.share(ix) * 100.);
        let is_much = plan.has_numbers() && plan.weight(ix) != Weight::Light;
        let mono = cx.theme().mono_font_family.clone();
        let mut facts = facts(node, plan.blocks);
        if plan.has_numbers() && !is_much {
            facts.insert(0, ("Takes".to_owned(), share.clone()));
        }
        let facts = facts.into_iter().map(|(name, value)| {
            // These are parts of SQL.
            let is_code = [FINDS, KEEPS].contains(&name.as_str());
            h_flex()
                .items_start()
                .gap(ui::size(10.))
                .body()
                .child(
                    div()
                        .w(ui::size(124.))
                        .flex_shrink_0()
                        .text_color(look.quiet)
                        .child(name),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(is_code, |this| this.font_family(mono.clone()).small_text())
                        .child(value),
                )
        });
        let facts: Vec<_> = facts.collect();
        Some(
            v_flex()
                .id("details")
                .w(ui::size(320.))
                .h_full()
                .flex_shrink_0()
                .overflow_y_scroll()
                .border_l_1()
                .border_color(look.line)
                .p(ui::size(18.))
                .gap(ui::size(8.))
                .child(
                    div()
                        .part_title()
                        .text_size(ui::size(17.))
                        .child(node.kind.clone()),
                )
                .children(
                    node.target
                        .clone()
                        .map(|target| div().body().text_color(look.quiet).child(target)),
                )
                .when(is_much, |this| {
                    this.child(ui::note(NoteKind::Warning, format!("Takes {share}"), cx))
                })
                .children(misjudged(node).map(|text| ui::note(NoteKind::Warning, text, cx)))
                .children(facts),
        )
    }
}

/// The numbers of the whole plan.
fn summary(plan: &Plan) -> String {
    if !plan.has_numbers() {
        return "the steps the database would take, from top to bottom".into();
    }
    let result = plan.root().map(|root| match root.actual {
        Some(actual) => ui::count(actual.total_rows().round() as usize, "row", "rows"),
        None => format!(
            "cost {}, {} expected",
            rows(root.total_cost),
            ui::count(root.estimated_rows.round() as usize, "row", "rows"),
        ),
    });
    let result = result.unwrap_or_default();
    if !plan.analyzed {
        return format!("only estimated, it didn’t run: {result}");
    }
    let times = [
        plan.execution_time.map(milliseconds),
        plan.planning_time
            .map(|time| format!("{} to plan", milliseconds(time))),
        plan.compile_time
            .map(|time| format!("{} to compile", milliseconds(time))),
    ];
    let parts: Vec<_> = times.into_iter().flatten().chain([result]).collect();
    parts.join(", ")
}

fn tip_row(
    ix: usize,
    tip: &Tip,
    connection: Uuid,
    cx: &mut Context<PlanView>,
) -> impl IntoElement + use<> {
    let look = *cx.look();
    let node = tip.node;
    h_flex()
        .id(("tip", ix))
        .px(ui::size(12.))
        .py(ui::size(10.))
        .gap(ui::size(10.))
        .items_start()
        .border_b_1()
        .border_color(look.row_line)
        .hover(move |this| this.bg(look.chosen.opacity(0.35)))
        .on_click(cx.listener(move |this, _, _, cx| this.select(node, cx)))
        .child(
            Icon::new(IconName::Lightbulb)
                .size(ui::size(16.))
                .mt(ui::size(2.))
                .text_color(look.warning),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().part_title().body().child(tip.title.clone()))
                .child(div().body().text_color(look.quiet).child(tip.why.clone()))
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
                            ui::button(("open", ix))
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

const FINDS: &str = "Finds rows by";
const KEEPS: &str = "Keeps rows where";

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
        add(FINDS, condition.clone());
    }
    if let Some(filter) = &node.filter {
        add(KEEPS, filter.clone());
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
    // Their sum is there already.
    let is_removed =
        |name: &str| node.removed_rows.is_some() && name.starts_with("Rows Removed by");
    let details = node.details.iter();
    facts.extend(details.filter(|(name, _)| !is_removed(name)).cloned());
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
        .p(ui::size(12.))
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item((0..lines.len()).max_by_key(|ix| lines[*ix].len()))
        .font_family(cx.theme().mono_font_family.clone())
        .body()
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
            return view.child(ui::empty(
                Scene::Sleep,
                "This plan was too large to keep",
                "Explain the statement again to see it.",
            ));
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
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(content)
                            .when(self.shape == Shape::Diagram, |this| {
                                this.child(self.zoom_buttons(cx))
                            }),
                    )
                    .children(selected.and_then(|ix| self.details(plan, ix, cx))),
            )
            .when(!explained.tips.is_empty(), |this| {
                this.child(self.tips(explained, cx))
            })
    }
}
