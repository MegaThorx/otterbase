//! Two texts side by side, with the lines and words marked that differ.

use std::ops::Range;

use gpui_kit::{
    component::{
        ActiveTheme as _, h_flex, scroll::ScrollableElement as _, spinner::Spinner, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::compare::{Line, LineKind, Piece, side_by_side};

const NUMBER: Pixels = px(38.);

/// The left text is what is there, the right one what is wanted.
pub struct SideBySide {
    titles: (SharedString, SharedString),
    lines: Vec<Shown>,
    list: ListState,
    /// `None` once the texts are there.
    working: Option<Task<()>>,
    is_empty: (bool, bool),
}

/// A line, ready to be drawn.
struct Shown {
    kind: LineKind,
    left: Option<Half>,
    right: Option<Half>,
}

struct Half {
    number: SharedString,
    text: SharedString,
    changed: Vec<Range<usize>>,
}

impl Half {
    fn new((number, pieces): (usize, Vec<Piece>)) -> Self {
        let mut text = String::new();
        let mut changed = Vec::new();
        for piece in pieces {
            let start = text.len();
            text += &piece.text.replace('\t', "    ");
            if piece.changed && text.len() > start {
                changed.push(start..text.len());
            }
        }
        // An empty one has no height.
        if text.is_empty() {
            text.push(' ');
        }
        Self {
            number: number.to_string().into(),
            text: text.into(),
            changed,
        }
    }
}

impl Shown {
    fn new(line: Line) -> Self {
        Self {
            kind: line.kind,
            left: line.left.map(Half::new),
            right: line.right.map(Half::new),
        }
    }
}

impl SideBySide {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self {
            titles: Default::default(),
            lines: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(300.)),
            working: None,
            is_empty: (true, true),
        }
    }

    pub fn set_titles(
        &mut self,
        left: impl Into<SharedString>,
        right: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.titles = (left.into(), right.into());
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.working = None;
        self.lines.clear();
        self.list.reset(0);
        cx.notify();
    }

    /// `texts` makes them on another thread.
    pub fn set(
        &mut self,
        texts: impl FnOnce() -> (String, String) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let work = cx.background_spawn(async move {
            let (left, right) = texts();
            let is_empty = (left.trim().is_empty(), right.trim().is_empty());
            let lines = side_by_side(left.trim_end(), right.trim_end());
            let lines: Vec<_> = lines.into_iter().map(Shown::new).collect();
            (lines, is_empty)
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let (lines, is_empty) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                this.list.reset(lines.len());
                let first = lines.iter().position(|line| line.kind != LineKind::Same);
                this.lines = lines;
                this.is_empty = is_empty;
                // With a little of what comes before it.
                this.list.scroll_to(ListOffset {
                    item_ix: first.map_or(0, |first| first.saturating_sub(3)),
                    offset_in_item: px(0.),
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Both texts with their marks, for tests.
    #[cfg(test)]
    pub fn marked(&self) -> Vec<(LineKind, String, String)> {
        let text = |half: &Option<Half>| {
            let half = half.as_ref();
            half.map_or(String::new(), |half| {
                let mut text = half.text.to_string();
                for range in half.changed.iter().rev() {
                    text.insert(range.end, ']');
                    text.insert(range.start, '[');
                }
                text
            })
        };
        let lines = self.lines.iter();
        lines
            .map(|line| (line.kind, text(&line.left), text(&line.right)))
            .collect()
    }

    fn half(half: Option<&Half>, is_left: bool, kind: LineKind, cx: &App) -> Div {
        let theme = cx.theme();
        let color = match is_left {
            true => theme.danger,
            false => theme.success,
        };
        let is_marked = kind != LineKind::Same && half.is_some();
        let sign = match (is_marked, is_left) {
            (false, _) => " ",
            (true, true) => "−",
            (true, false) => "+",
        };
        let row = h_flex()
            .flex_1()
            .flex_basis(px(0.))
            .min_w_0()
            .items_start()
            .when(is_left, |row| row.border_r_1().border_color(theme.border))
            .when(is_marked, |row| row.bg(color.opacity(0.1)));
        let Some(half) = half else {
            return row.bg(theme.muted.opacity(0.5));
        };
        let style = HighlightStyle {
            background_color: Some(color.opacity(0.35)),
            ..HighlightStyle::default()
        };
        let marks = half.changed.iter().map(|range| (range.clone(), style));
        row.child(
            div()
                .w(NUMBER)
                .flex_shrink_0()
                .pr_2()
                .text_right()
                .text_color(theme.muted_foreground.opacity(0.7))
                .child(half.number.clone()),
        )
        .child(
            div()
                .w_4()
                .flex_shrink_0()
                .when(is_marked, |sign| sign.text_color(color))
                .child(sign),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pr_2()
                .child(StyledText::new(half.text.clone()).with_highlights(marks)),
        )
    }

    fn line(&self, ix: usize, cx: &App) -> AnyElement {
        let Some(line) = self.lines.get(ix) else {
            return div().into_any_element();
        };
        h_flex()
            .w_full()
            .items_stretch()
            .py(px(1.))
            .child(Self::half(line.left.as_ref(), true, line.kind, cx))
            .child(Self::half(line.right.as_ref(), false, line.kind, cx))
            .into_any_element()
    }
}

impl Render for SideBySide {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let title = |text: &SharedString, is_missing: bool| {
            h_flex()
                .flex_1()
                .flex_basis(px(0.))
                .min_w_0()
                .px_3()
                .gap_2()
                .child(div().min_w_0().truncate().child(text.clone()))
                .when(is_missing, |title| {
                    title.child(div().flex_shrink_0().text_color(muted).child("isn't there"))
                })
        };
        let is_ready = self.working.is_none() && !self.lines.is_empty();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(28.))
                    .text_sm()
                    .border_b_1()
                    .border_color(border)
                    .child(title(&self.titles.0, is_ready && self.is_empty.0))
                    .child(title(&self.titles.1, is_ready && self.is_empty.1)),
            )
            .child(match self.working.is_some() && self.lines.is_empty() {
                true => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new())
                    .into_any_element(),
                false => div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .child(
                        list(
                            self.list.clone(),
                            cx.processor(|this, ix, _, cx| this.line(ix, cx)),
                        )
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.list)
                    .into_any_element(),
            })
    }
}
