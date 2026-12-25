//! Who waits for whom, as a drawing: whoever holds the others up is on the
//! left, and those that wait are to the right of it.

use gpui_kit::{
    base::TestSupportExt as _,
    component::{
        h_flex,
        scroll::{Scrollbar, ScrollbarMode},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{LockRow, ServerSession};

use super::{
    actions::age,
    activity::{ActivityView, end},
};
use crate::{
    features::query,
    ui::{self, ActiveLook as _, Letters as _, size},
};

const WIDTH: f32 = 330.;
const HEIGHT: f32 = 104.;
/// Between a session and those that wait for it. The lines are there.
/// With this, three of them fit beside the tree of a window 1440 px wide.
const ACROSS: f32 = 56.;
const BETWEEN: f32 = 20.;
const MARGIN: f32 = 20.;

/// How far down each of the rows goes, in cards. Whoever waits last in a line
/// gets a place of its own, and the others are in the middle of those that
/// wait for them.
fn heights(depths: &[usize]) -> Vec<f32> {
    let mut heights = vec![0.; depths.len()];
    let mut free = depths
        .iter()
        .enumerate()
        .filter(|(ix, _)| waiting(depths, *ix).next().is_none())
        .count() as f32;
    // From the end, so that those below are already placed.
    for ix in (0..depths.len()).rev() {
        let mut below = waiting(depths, ix);
        heights[ix] = match below.next() {
            Some(first) => {
                let last = below.last().unwrap_or(first);
                f32::midpoint(heights[first], heights[last])
            }
            None => {
                free -= 1.;
                free
            }
        };
    }
    heights
}

/// The rows that are directly below this one.
fn waiting(depths: &[usize], ix: usize) -> impl Iterator<Item = usize> {
    let depth = depths[ix];
    let below = depths.iter().enumerate().skip(ix + 1);
    below
        .take_while(move |(_, other)| **other > depth)
        .filter(move |(_, other)| **other == depth + 1)
        .map(|(ix, _)| ix)
}

fn left(depth: usize) -> f32 {
    MARGIN + (WIDTH + ACROSS) * depth as f32
}

fn top(height: f32) -> f32 {
    4. + (HEIGHT + BETWEEN) * height
}

/// “One session keeps two others waiting”
pub fn summary(rows: &[LockRow]) -> String {
    let blockers = rows.iter().filter(|row| row.depth == 0);
    let many = blockers.clone().count();
    let waiting = blockers.map(|row| row.blocks).sum::<usize>();
    match (many, waiting) {
        (0, _) => String::new(),
        (1, 1) => "One session keeps another one waiting".into(),
        (1, waiting) => format!("One session keeps {} others waiting", ui::grouped(waiting)),
        (many, _) => format!("{} sessions keep others waiting", ui::grouped(many)),
    }
}

impl ActivityView {
    /// Only draws what is in view, as hundreds can wait on a busy server.
    pub(super) fn drawing(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let depths: Vec<_> = self.locks.iter().map(|row| row.depth).collect();
        let heights = heights(&depths);
        let deepest = depths.iter().copied().max().unwrap_or_default();
        let lowest = heights.iter().copied().fold(0., f32::max);
        let scale = size(1.).to_pixels(window.rem_size());
        let room = self.scroll.bounds().size.height;
        let room = if room > px(0.) { room } else { px(1200.) };
        let from = -self.scroll.offset().y / scale - HEIGHT;
        let to = from + room / scale + 2. * HEIGHT;
        let is_seen = |height: f32| (from..to).contains(&top(height));
        let line = cx.look().quiet;
        let stroke = || div().absolute().bg(line);
        let mut lines = Vec::new();
        for (ix, depth) in depths.iter().enumerate() {
            let below: Vec<_> = waiting(&depths, ix).collect();
            let (Some(first), Some(last)) = (below.first(), below.last()) else {
                continue;
            };
            let middle = |height: f32| top(height) + HEIGHT / 2.;
            let start = left(*depth) + WIDTH;
            let bend = start + ACROSS / 2.;
            let (upper, lower) = (middle(heights[*first]), middle(heights[*last]));
            lines.push(
                stroke()
                    .left(size(start))
                    .top(size(middle(heights[ix])))
                    .w(size(ACROSS / 2.))
                    .h(px(2.)),
            );
            lines.push(
                stroke()
                    .left(size(bend))
                    .top(size(upper))
                    .w(px(2.))
                    .h(size(lower - upper)),
            );
            lines.extend(below.iter().filter(|ix| is_seen(heights[**ix])).map(|ix| {
                stroke()
                    .left(size(bend))
                    .top(size(middle(heights[*ix])))
                    .w(size(ACROSS / 2.))
                    .h(px(2.))
            }));
        }
        let cards: Vec<_> = (0..depths.len())
            .filter(|ix| is_seen(heights[*ix]))
            .filter_map(|ix| {
                let card = self.lock_card(ix, cx)?;
                Some(
                    div()
                        .absolute()
                        .left(size(left(depths[ix])))
                        .top(size(top(heights[ix])))
                        .child(card),
                )
            })
            .collect();
        let drawing = div()
            .id("waiting")
            .size_full()
            .overflow_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .relative()
                    .w(size(left(deepest) + WIDTH + MARGIN))
                    .h(size(top(lowest) + HEIGHT + MARGIN))
                    .children(lines)
                    .children(cards),
            );
        div()
            .relative()
            .size_full()
            .child(drawing)
            // Stays in view, as a cut-off card alone is easy to overlook.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(Scrollbar::new(&self.scroll).mode(ScrollbarMode::Always)),
            )
            .into_any_element()
    }

    fn lock_card(&self, ix: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.locks.get(ix)?;
        let session = self.activity.sessions.get(row.session)?.clone();
        let look = *cx.look();
        let is_root = session.blocked_by.is_empty();
        let what = match &session.wanted {
            _ if row.is_deadlock => "waits for one before it: a deadlock".to_owned(),
            Some(wanted) => format!("waits for {} on {}", wanted.mode, wanted.object),
            None if is_root => session.state.name().to_owned(),
            None => "waits".to_owned(),
        };
        let waiting = session.wanted.as_ref().and_then(|wanted| wanted.waiting);
        let time = waiting.or_else(|| session.duration());
        let sql = session.statement.clone().unwrap_or_default();
        let id = session.id;
        let is_chosen = self.selected_lock == Some(id);
        let can_end = is_root && session.is_client && !session.is_own;
        let server = self.server.clone();
        let edge = if is_root { look.warning } else { look.danger };
        Some(
            v_flex()
                .id(("lock", ix))
                .test_support()
                .w(size(WIDTH))
                .h(size(HEIGHT))
                .px(size(16.))
                .py(size(10.))
                .gap(size(2.))
                .rounded(size(18.))
                .border_2()
                .border_color(edge)
                .bg(if is_chosen { look.chosen } else { look.raised })
                .when(!is_chosen, |this| {
                    this.hover(move |this| this.bg(look.chosen.opacity(0.5)))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected_lock = Some(id);
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .gap(size(8.))
                        .body()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .title_font()
                                .font_weight(FontWeight::BOLD)
                                .child(name(&session)),
                        )
                        .children(time.map(|time| {
                            div()
                                .flex_shrink_0()
                                .text_color(if is_chosen { look.text } else { look.quiet })
                                .child(age(time))
                        })),
                )
                .child(
                    div()
                        .truncate()
                        .small_text()
                        .font_family(ui::CODE_FONT)
                        .child(query::one_line(&sql)),
                )
                .child(ui::gap())
                .child(
                    h_flex()
                        .gap(size(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .small_text()
                                .text_color(match is_chosen {
                                    true => look.text,
                                    false if is_root => look.quiet,
                                    false => look.danger,
                                })
                                .child(what),
                        )
                        .when(can_end, |this| {
                            this.child(
                                ui::danger_button(("end-lock", ix), "End session…").on_click(
                                    move |_, window, cx| {
                                        cx.stop_propagation();
                                        end(&server, session.clone(), window, cx);
                                    },
                                ),
                            )
                        }),
                )
                .into_any_element(),
        )
    }
}

/// “8121, shop_admin in psql”
fn name(session: &ServerSession) -> String {
    let who = [&session.user, &session.application];
    let who: Vec<_> = who.into_iter().filter(|part| !part.is_empty()).collect();
    match who.as_slice() {
        [] => session.id.to_string(),
        [one] => format!("{}, {one}", session.id),
        [user, application, ..] => format!("{}, {user} in {application}", session.id),
    }
}

#[cfg(test)]
mod tests {
    use otterbase_core::admin::LockRow;

    use super::{heights, summary};

    fn row(depth: usize, blocks: usize) -> LockRow {
        LockRow {
            session: 0,
            depth,
            blocks,
            is_deadlock: false,
        }
    }

    #[test]
    fn whoever_blocks_is_in_the_middle_of_those_that_wait() {
        assert!(heights(&[]).is_empty());
        assert_eq!(heights(&[0, 1]), [0., 0.]);
        assert_eq!(heights(&[0, 1, 1]), [0.5, 0., 1.]);
        // Two that block somebody, the first through another one.
        assert_eq!(
            heights(&[0, 1, 2, 2, 1, 0, 1]),
            [1.25, 0.5, 0., 1., 2., 3., 3.]
        );
    }

    #[test]
    fn says_how_many_wait() {
        assert_eq!(summary(&[]), "");
        let one = [row(0, 1), row(1, 0)];
        assert_eq!(summary(&one), "One session keeps another one waiting");
        let two = [row(0, 2), row(1, 0), row(1, 0)];
        assert_eq!(summary(&two), "One session keeps 2 others waiting");
        let many = [row(0, 1), row(1, 0), row(0, 1), row(1, 0)];
        assert_eq!(summary(&many), "2 sessions keep others waiting");
    }
}
