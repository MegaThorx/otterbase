//! The steps as boxes. Rows flow to the root, which is at the left or at the
//! top, and the lines are thicker where there are more of them.

use gpui_kit::{
    component::{h_flex, v_flex},
    prelude::*,
    *,
};
use otterbase_core::admin::{Misjudged, Plan, PlanNode, Weight};

use super::view::{PlanView, milliseconds, rows};
use crate::ui::{self, ActiveLook as _, Letters as _, diagram::paint_dots};

const CARD: Size<f32> = Size {
    width: 210.,
    height: 84.,
};
/// Between a step and the next, and between those side by side.
const AHEAD: f32 = 40.;
const ASIDE: f32 = 24.;
const MARGIN: f32 = 24.;
/// The buttons for the size float there.
const BELOW: f32 = 48.;

/// Smaller than this, nobody can read it.
const SMALLEST: f32 = 0.78;

/// An estimate is only pointed out if it is this many times off.
pub const WRONG: f64 = 10.;

pub fn weight_color(weight: Weight, cx: &App) -> Hsla {
    let look = cx.look();
    match weight {
        Weight::Heavy => look.danger,
        Weight::Notable => look.warning,
        Weight::Light => look.success,
    }
}

pub fn misjudged(node: &PlanNode) -> Option<String> {
    let misjudged = node.misjudged()?;
    let factor = misjudged.factor();
    if factor < WRONG {
        return None;
    }
    let factor = rows(factor.round());
    Some(match misjudged {
        Misjudged::More(_) => format!("{factor}× more rows than expected"),
        Misjudged::Fewer(_) => format!("{factor}× fewer rows than expected"),
    })
}

/// How many rows a step passes on.
fn passed(node: &PlanNode) -> f64 {
    node.actual
        .map_or(node.estimated_rows, |actual| actual.total_rows())
}

/// Where everything goes, at full size.
struct Layout {
    cards: Vec<Point<f32>>,
    size: Size<f32>,
    /// The root is at the top, not at the left.
    is_upright: bool,
}

impl Layout {
    fn new(plan: &Plan, is_upright: bool) -> Self {
        let places = plan.places().into_iter();
        let cards: Vec<_> = places
            .map(|place| match is_upright {
                true => point(
                    MARGIN + place.row * (CARD.width + ASIDE),
                    MARGIN + place.column * (CARD.height + AHEAD),
                ),
                false => point(
                    MARGIN + place.column * (CARD.width + AHEAD),
                    MARGIN + place.row * (CARD.height + ASIDE),
                ),
            })
            .collect();
        let right = cards.iter().map(|at| at.x).fold(0., f32::max);
        let bottom = cards.iter().map(|at| at.y).fold(0., f32::max);
        Self {
            cards,
            size: size(
                right + CARD.width + MARGIN,
                bottom + CARD.height + MARGIN + BELOW,
            ),
            is_upright,
        }
    }

    fn fit(&self, space: Size<f32>) -> f32 {
        let fit = (space.width / self.size.width).min(space.height / self.size.height);
        fit.clamp(SMALLEST, 1.)
    }

    /// Whichever way round shows more of it.
    fn best(plan: &Plan, space: Size<f32>) -> Self {
        let (across, upright) = (Self::new(plan, false), Self::new(plan, true));
        let hidden = |layout: &Self| {
            let zoom = layout.fit(space);
            let over = |size: f32, space: f32| (size * zoom / space.max(1.)).max(1.);
            over(layout.size.width, space.width) * over(layout.size.height, space.height) / zoom
        };
        match hidden(&upright) < hidden(&across) {
            true => upright,
            false => across,
        }
    }
}

/// How the drawing is looked at.
#[derive(Default)]
pub struct Camera {
    scroll: ScrollHandle,
    /// `None` fits it into the view.
    zoom: Option<f32>,
    last: f32,
    is_placed: bool,
}

impl Camera {
    pub fn zoom_by(&mut self, factor: f32) {
        let last = if self.last > 0. { self.last } else { 1. };
        self.zoom = Some((last * factor).clamp(0.3, 2.));
    }

    /// As it was designed.
    pub fn full(&mut self) {
        self.zoom = Some(1.);
    }

    /// `None` until it was drawn once.
    pub fn scale(&self) -> Option<f32> {
        (self.last > 0.).then_some(self.last)
    }

    pub fn fit(&mut self) {
        self.zoom = None;
        self.is_placed = false;
    }
}

pub fn diagram(
    plan: &Plan,
    selected: Option<usize>,
    camera: &mut Camera,
    cx: &mut Context<PlanView>,
) -> AnyElement {
    let space = camera.scroll.bounds().size;
    let space = size(f32::from(space.width), f32::from(space.height));
    let frame = div()
        .id("diagram")
        .size_full()
        .overflow_scroll()
        .track_scroll(&camera.scroll);
    if space.width <= 0. {
        // The size of the view is known after it was laid out once.
        let view = cx.entity_id();
        return frame
            .child(canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                },
            ))
            .into_any_element();
    }
    let layout = Layout::best(plan, space);
    let zoom = camera.zoom.unwrap_or_else(|| layout.fit(space));
    camera.last = zoom;
    let (width, height) = (layout.size.width * zoom, layout.size.height * zoom);
    if !camera.is_placed {
        // The selected step is the most expensive one at first.
        camera.is_placed = true;
        let at = selected.map_or_else(Point::default, |ix| layout.cards[ix]);
        let start = |at: f32, card: f32, all: f32, space: f32| {
            let middle = (at + card / 2.) * zoom;
            px(-(middle - space / 2.).clamp(0., (all - space).max(0.)))
        };
        camera.scroll.set_offset(point(
            start(at.x, CARD.width, width, space.width),
            start(at.y, CARD.height, height, space.height),
        ));
    }
    let most = plan.nodes.iter().map(passed).fold(1., f64::max);

    let mut lines = Vec::new();
    for (ix, node) in plan.nodes.iter().enumerate() {
        if let Some(parent) = node.parent {
            // By the logarithm: a million rows would hide everything else.
            let share = (passed(node) + 1.).ln() / (most + 1.).ln();
            let (from, to) = (layout.cards[ix], layout.cards[parent]);
            let (from, to) = match layout.is_upright {
                true => (
                    from + point(CARD.width / 2., 0.),
                    to + point(CARD.width / 2., CARD.height),
                ),
                false => (
                    from + point(0., CARD.height / 2.),
                    to + point(CARD.width, CARD.height / 2.),
                ),
            };
            lines.push((from, to, 1. + 5. * share as f32));
        }
    }
    let look = cx.look();
    let color = look.sheet.blend(look.quiet.opacity(0.6));
    let is_upright = layout.is_upright;
    let connectors = canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let at = |place: Point<f32>| {
                let place = bounds.origin + point(px(place.x * zoom), px(place.y * zoom));
                place.map(|side| side.round())
            };
            for (from, to, width) in &lines {
                let width = (width * zoom).round().max(1.);
                let (from, to) = (at(*from), at(*to));
                // First ahead, then aside, then ahead again.
                let (near, far) = match is_upright {
                    true => {
                        let middle = ((from.y + to.y) / 2.).round();
                        (point(from.x, middle), point(to.x, middle))
                    }
                    false => {
                        let middle = ((from.x + to.x) / 2.).round();
                        (point(middle, from.y), point(middle, to.y))
                    }
                };
                let half = px((width / 2.).floor());
                for (one, other) in [(from, near), (near, far), (far, to)] {
                    let corner = point(one.x.min(other.x), one.y.min(other.y));
                    let end = point(one.x.max(other.x), one.y.max(other.y));
                    let far = px(width) - half;
                    let bounds =
                        Bounds::from_corners(corner - point(half, half), end + point(far, far));
                    window.paint_quad(fill(bounds, color));
                }
            }
        },
    )
    .absolute()
    .size_full();

    let scroll = camera.scroll.clone();
    let dots = canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            paint_dots(bounds, bounds.origin + scroll.offset(), window, cx);
        },
    )
    .absolute()
    .size_full();

    let cards: Vec<_> = layout
        .cards
        .iter()
        .enumerate()
        .map(|(ix, at)| card(plan, ix, *at, zoom, selected == Some(ix), cx))
        .collect();
    let frame = frame.child(
        div()
            .relative()
            .flex_shrink_0()
            .ml(px(((space.width - width) / 2.).max(0.)))
            .w(px(width))
            .h(px(height))
            .child(connectors)
            .children(cards),
    );
    // The dots move, but aren't cut off where the steps end.
    div()
        .relative()
        .size_full()
        .child(dots)
        .child(frame)
        .into_any_element()
}

fn card(
    plan: &Plan,
    ix: usize,
    at: Point<f32>,
    zoom: f32,
    is_selected: bool,
    cx: &mut Context<PlanView>,
) -> impl IntoElement + use<> {
    let look = *cx.look();
    let node = &plan.nodes[ix];
    let share = plan.share(ix);
    let color = weight_color(plan.weight(ix), cx);
    let wrong = misjudged(node);
    let is_skipped = node.actual.is_some_and(|actual| actual.is_skipped());
    let cost = match node.actual {
        Some(actual) => milliseconds(actual.own_time),
        None => format!("cost {}", rows(node.own_cost.round())),
    };
    let about = match is_skipped {
        true => "never ran".to_owned(),
        false if !plan.has_numbers() => node.index.clone().unwrap_or_default(),
        false => format!(
            "{} · {cost}",
            ui::count(passed(node).round() as usize, "row", "rows")
        ),
    };
    div()
        .id(("step", ix))
        .absolute()
        .left(px(at.x * zoom))
        .top(px(at.y * zoom))
        .w(px(CARD.width * zoom))
        .h(px(CARD.height * zoom))
        .flex()
        .flex_col()
        .justify_between()
        .overflow_hidden()
        .px(px(14. * zoom))
        .py(px(12. * zoom))
        .rounded(px(16. * zoom))
        .border_2()
        .border_color(match is_selected {
            true => look.accent,
            false => look.raised,
        })
        .bg(look.raised)
        .when(is_skipped, |this| this.opacity(0.55))
        .cursor_pointer()
        .when(!is_selected, |this| {
            this.hover(move |this| this.border_color(look.quiet))
        })
        .on_click(cx.listener(move |this, _, _, cx| this.select(ix, cx)))
        .role(Role::Button)
        .aria_label(node.title())
        .child(
            v_flex()
                .line_height(relative(1.45))
                .child(
                    h_flex()
                        .gap(px(6. * zoom))
                        .text_size(px(13. * zoom))
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w_full()
                                .truncate()
                                .title_font()
                                .child(node.kind.clone()),
                        )
                        .children(
                            node.target
                                .clone()
                                .map(|target| div().min_w_0().truncate().child(target)),
                        ),
                )
                .child(div().truncate().text_size(px(12. * zoom)).map(|this| {
                    match &wrong {
                        Some(_) => this
                            .text_color(look.warning)
                            .child(format!("{about} · ⚠ estimate")),
                        None => this.text_color(look.quiet).child(about),
                    }
                })),
        )
        .when(plan.has_numbers(), |this| {
            this.child(
                // Its share of the whole.
                h_flex()
                    .gap(px(8. * zoom))
                    .child(
                        div()
                            .flex_1()
                            .h(px(6. * zoom))
                            .rounded(px(3. * zoom))
                            .bg(look.field)
                            .child(
                                div()
                                    .h_full()
                                    .min_w(px(3. * zoom))
                                    .w(relative(share as f32))
                                    .rounded(px(3. * zoom))
                                    .bg(color),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .title_font()
                            .text_size(px(12. * zoom))
                            .line_height(relative(1.))
                            .child(format!("{:.0} %", share * 100.)),
                    ),
            )
        })
}
