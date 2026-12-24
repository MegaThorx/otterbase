//! The steps as an indented table.

use std::ops::Range;

use gpui_kit::{
    component::{ActiveTheme as _, h_flex, v_flex},
    prelude::*,
    *,
};
use otterbase_core::{
    admin::{Plan, PlanNode},
    chart::Unit,
};

use super::{
    diagram::{misjudged, weight_color},
    view::{PlanView, milliseconds, rows},
};
use crate::ui;

struct Column {
    title: &'static str,
    width: f32,
    text: fn(&PlanNode) -> String,
    /// Not every server knows everything.
    is_known: fn(&PlanNode) -> bool,
}

const COST: Column = Column {
    title: "Cost",
    width: 76.,
    text: |node| rows(node.total_cost.round()),
    is_known: |node| node.total_cost > 0.,
};
const ESTIMATED: Column = Column {
    title: "Rows expected",
    width: 104.,
    text: |node| match node.actual.is_some() && node.has_no_estimate {
        true => String::new(),
        false => rows(node.estimated_rows),
    },
    is_known: |node| node.actual.is_some() || node.estimated_rows > 0.,
};
const INDEX: Column = Column {
    title: "Index",
    width: 220.,
    text: |node| node.index.clone().unwrap_or_default(),
    is_known: |node| node.has_no_estimate && node.actual.is_none() && node.index.is_some(),
};
const BUFFERS: Column = Column {
    title: "Blocks",
    width: 64.,
    text: |node| {
        let buffers = node.buffers.unwrap_or_default();
        rows(buffers.hit + buffers.read)
    },
    is_known: |node| node.buffers.is_some(),
};

const PLANNED: &[Column] = &[
    ESTIMATED,
    Column {
        title: "Row size",
        width: 90.,
        text: |node| Unit::Bytes.exact(node.width),
        is_known: |node| node.width > 0.,
    },
    COST,
    INDEX,
];

const MEASURED: &[Column] = &[
    Column {
        title: "Total time",
        width: 80.,
        text: |node| {
            node.actual
                .map_or_else(String::new, |actual| milliseconds(actual.time))
        },
        is_known: |_| true,
    },
    Column {
        title: "Rows",
        width: 70.,
        text: |node| {
            node.actual
                .map_or_else(String::new, |actual| rows(actual.rows))
        },
        is_known: |_| true,
    },
    ESTIMATED,
    Column {
        title: "Loops",
        width: 54.,
        text: |node| {
            node.actual
                .map_or_else(String::new, |actual| rows(actual.loops))
        },
        is_known: |_| true,
    },
    BUFFERS,
    COST,
];

/// Wide enough for the bar and the time.
const OWN: f32 = 140.;

fn columns(plan: &Plan) -> Vec<&'static Column> {
    let all = match plan.analyzed {
        true => MEASURED,
        false => PLANNED,
    };
    let is_known = |column: &&Column| plan.nodes.iter().any(column.is_known);
    all.iter().filter(is_known).collect()
}

pub fn steps(plan: &Plan, cx: &mut Context<PlanView>) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let own = match plan.analyzed {
        true => "Own time",
        false => "Own cost",
    };
    let header = h_flex()
        .h(px(30.))
        .flex_shrink_0()
        .px_3()
        .gap_3()
        .text_sm()
        .text_color(theme.muted_foreground)
        .bg(theme.table_head)
        .border_b_1()
        .border_color(theme.border)
        .child(div().flex_1().min_w(px(220.)).child("Step"))
        .when(plan.has_numbers(), |this| {
            this.child(div().w(px(OWN)).flex_shrink_0().text_right().child(own))
        })
        .children(columns(plan).into_iter().map(|column| {
            div()
                .w(px(column.width))
                .flex_shrink_0()
                .text_right()
                .child(column.title)
        }));
    let rows = cx.processor(|this: &mut PlanView, range: Range<usize>, _, cx| {
        range.filter_map(|ix| row(this, ix, cx)).collect::<Vec<_>>()
    });
    div().id("table").size_full().overflow_x_scroll().child(
        v_flex().h_full().min_w(px(900.)).child(header).child(
            div()
                .flex_1()
                .min_h_0()
                .child(uniform_list("steps", plan.nodes.len(), rows).size_full()),
        ),
    )
}

fn row(this: &PlanView, ix: usize, cx: &mut Context<PlanView>) -> Option<AnyElement> {
    let plan = this.plan()?;
    let node = plan.nodes.get(ix)?;
    let theme = cx.theme();
    let share = plan.share(ix);
    let color = weight_color(plan.weight(ix), cx);
    let own = match node.actual {
        Some(actual) => milliseconds(actual.own_time),
        None => rows(node.own_cost.round()),
    };
    let wrong = misjudged(node);
    let is_selected = this.selected == Some(ix);
    let is_skipped = node.actual.is_some_and(|actual| actual.is_skipped());
    Some(
        h_flex()
            .id(ix)
            .w_full()
            .h(px(30.))
            .px_3()
            .gap_3()
            .text_sm()
            .border_b_1()
            .border_color(theme.border.opacity(0.5))
            .when(is_selected, |this| this.bg(theme.list_active))
            .when(!is_selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .when(is_skipped, |this| this.opacity(0.55))
            .on_click(cx.listener(move |this, _, _, cx| this.select(ix, cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(220.))
                    .pl(px(12. * node.depth as f32))
                    .gap_1p5()
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(FontWeight::MEDIUM)
                            .child(node.kind.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(node.target.clone().unwrap_or_default()),
                    ),
            )
            .when(plan.has_numbers(), |this| {
                this.child(
                    h_flex()
                        .w(px(OWN))
                        .flex_shrink_0()
                        .gap_2()
                        .child(
                            div().flex_1().h(px(6.)).child(
                                div()
                                    .h_full()
                                    .w(relative(share as f32))
                                    .rounded_r(px(3.))
                                    .bg(color.unwrap_or(ui::series_color(0, cx))),
                            ),
                        )
                        .child(div().w(px(72.)).flex_shrink_0().text_right().child(own)),
                )
            })
            .children(columns(plan).into_iter().map(|column| {
                let is_wrong = wrong.is_some() && column.title == ESTIMATED.title;
                div()
                    .w(px(column.width))
                    .flex_shrink_0()
                    .text_right()
                    .truncate()
                    .when(is_wrong, |this| this.text_color(theme.warning))
                    .child((column.text)(node))
            }))
            .into_any_element(),
    )
}
