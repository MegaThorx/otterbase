//! Two texts side by side, with the lines and words marked that differ.

use std::{ops::Range, sync::Arc};

use gpui_kit::{
    component::{
        ActiveTheme as _, h_flex,
        highlighter::{HighlightTheme, SyntaxHighlighter},
        input::Rope,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::compare::{Line, LineKind, Piece, side_by_side};

use crate::ui::{ActiveLook as _, Letters as _, size};

/// Longer texts stay without the colors of SQL, as nobody waits for them.
const COLORED: usize = 1_000_000;

type Styles = Vec<(Range<usize>, HighlightStyle)>;

/// The left text is what is there, the right one what is wanted.
pub struct SideBySide {
    titles: (SharedString, SharedString),
    lines: Vec<Shown>,
    /// The texts and the colors they were made with.
    texts: Arc<(String, String)>,
    colors: Option<Arc<HighlightTheme>>,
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
    /// The colors of SQL.
    styles: Styles,
}

/// The colors of each line of a text.
fn styles_of(text: &str, theme: &HighlightTheme) -> Vec<Styles> {
    if text.len() > COLORED {
        return Vec::new();
    }
    let mut highlighter = SyntaxHighlighter::new("sql");
    highlighter.update(None, &Rope::from(text), None);
    let styles = highlighter.styles(&(0..text.len()), theme);
    let mut start = 0;
    let mut first = 0;
    let lines = text.split('\n').map(|line| {
        let here = start..start + line.len();
        start = here.end + 1;
        while styles.get(first).is_some_and(|it| it.0.end <= here.start) {
            first += 1;
        }
        let styles = styles[first..].iter();
        let styles = styles.take_while(|(range, _)| range.start < here.end);
        // Tabs are drawn wider than they are.
        let at = |offset: usize| {
            let offset = offset.clamp(here.start, here.end) - here.start;
            offset + 3 * line[..offset].matches('\t').count()
        };
        let styles = styles.map(|(range, style)| (at(range.start)..at(range.end), *style));
        styles.filter(|(range, _)| !range.is_empty()).collect()
    });
    lines.collect()
}

impl Half {
    fn new((number, pieces): (usize, Vec<Piece>), styles: &[Styles]) -> Self {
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
            // Never colors for more than there is.
            styles: styles
                .get(number - 1)
                .filter(|all| all.last().is_none_or(|(range, _)| range.end <= text.len()))
                .cloned()
                .unwrap_or_default(),
            text: text.into(),
            changed,
        }
    }
}

impl Shown {
    fn new(line: Line, left: &[Styles], right: &[Styles]) -> Self {
        Self {
            kind: line.kind,
            left: line.left.map(|half| Half::new(half, left)),
            right: line.right.map(|half| Half::new(half, right)),
        }
    }
}

impl SideBySide {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self {
            titles: Default::default(),
            lines: Vec::new(),
            texts: Arc::default(),
            colors: None,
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
        self.make(texts, true, cx);
    }

    fn make(
        &mut self,
        texts: impl FnOnce() -> (String, String) + Send + 'static,
        is_new: bool,
        cx: &mut Context<Self>,
    ) {
        let theme = cx.theme().highlight_theme.clone();
        self.colors = Some(theme.clone());
        let work = cx.background_spawn(async move {
            let (left, right) = texts();
            let is_empty = (left.trim().is_empty(), right.trim().is_empty());
            let texts = (left.trim_end().to_owned(), right.trim_end().to_owned());
            let lines = side_by_side(&texts.0, &texts.1);
            let left = styles_of(&texts.0, &theme);
            let right = styles_of(&texts.1, &theme);
            let lines = lines.into_iter();
            let lines: Vec<_> = lines.map(|line| Shown::new(line, &left, &right)).collect();
            (lines, is_empty, Arc::new(texts))
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let (lines, is_empty, texts) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                this.texts = texts;
                if !is_new {
                    // The same lines in other colors.
                    this.lines = lines;
                    return cx.notify();
                }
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

    fn half(half: Option<&Half>, is_left: bool, kind: LineKind, cx: &App) -> Div {
        let look = cx.look();
        let (color, background) = match is_left {
            true => (look.danger, look.removed),
            false => (look.success, look.added),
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
            .when(is_left, |row| row.border_r_1().border_color(look.line))
            .when(is_marked, |row| row.bg(background));
        let Some(half) = half else {
            return row.bg(look.window);
        };
        // Only words of it, or everything would be marked twice.
        let is_partly = half
            .changed
            .iter()
            .map(ExactSizeIterator::len)
            .sum::<usize>()
            < half.text.trim().len();
        let style = HighlightStyle {
            background_color: Some(color.opacity(0.28)),
            ..HighlightStyle::default()
        };
        let marks = half.changed.iter().filter(|_| is_partly);
        let marks = marks.map(|range| (range.clone(), style));
        // The colors of SQL can hardly be read on these backgrounds.
        let styles = half.styles.iter().filter(|_| !is_marked).cloned();
        let styles = combine_highlights(styles, marks);
        row.child(
            div()
                .w(size(40.))
                .flex_shrink_0()
                .pr(size(8.))
                .text_right()
                .text_color(if is_marked { look.text } else { look.quiet })
                .child(half.number.clone()),
        )
        .child(
            div()
                .w(size(16.))
                .flex_shrink_0()
                .when(is_marked, |sign| sign.text_color(look.text))
                .child(sign),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pr(size(8.))
                .child(StyledText::new(half.text.clone()).with_highlights(styles)),
        )
    }

    fn line(&self, ix: usize, cx: &App) -> AnyElement {
        let Some(line) = self.lines.get(ix) else {
            return div().into_any_element();
        };
        h_flex()
            .w_full()
            .items_stretch()
            .child(Self::half(line.left.as_ref(), true, line.kind, cx))
            .child(Self::half(line.right.as_ref(), false, line.kind, cx))
            .into_any_element()
    }
}

impl Render for SideBySide {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_other = |colors: &Arc<HighlightTheme>| {
            // The app makes them anew for each scheme.
            !Arc::ptr_eq(colors, &cx.theme().highlight_theme)
        };
        if self.working.is_none()
            && !self.lines.is_empty()
            && self.colors.as_ref().is_some_and(is_other)
        {
            let texts = self.texts.clone();
            self.make(move || (*texts).clone(), false, cx);
        }
        let look = *cx.look();
        let title = |text: &SharedString, is_missing: bool, is_left: bool| {
            h_flex()
                .flex_1()
                .flex_basis(px(0.))
                .min_w_0()
                .h_full()
                .px(size(14.))
                .gap(size(8.))
                .when(is_left, |title| title.border_r_1().border_color(look.line))
                .child(div().min_w_0().truncate().title_font().child(text.clone()))
                .when(is_missing, |title| {
                    title.child(
                        div()
                            .flex_shrink_0()
                            .text_color(look.quiet)
                            .child("isn't there"),
                    )
                })
        };
        let is_ready = self.working.is_none() && !self.lines.is_empty();
        v_flex()
            .size_full()
            .rounded(size(14.))
            .overflow_hidden()
            .bg(look.field)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(size(38.))
                    .body()
                    .rounded_t(size(14.))
                    .bg(look.window)
                    .child(title(&self.titles.0, is_ready && self.is_empty.0, true))
                    .child(title(&self.titles.1, is_ready && self.is_empty.1, false)),
            )
            .child(match self.working.is_some() && self.lines.is_empty() {
                true => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .body()
                    .text_color(look.quiet)
                    .child("Comparing…")
                    .into_any_element(),
                false => div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .body()
                    .line_height(size(22.))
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

#[cfg(test)]
mod tests {
    use gpui_kit::component::highlighter::HighlightTheme;

    use super::{Half, styles_of};

    #[test]
    fn colors_stay_within_their_line() {
        let text = "create table a (\n\tid int, -- größer\n\n\tb text default 'x\ny'\n);";
        let styles = styles_of(text, &HighlightTheme::default_dark());
        assert_eq!(styles.len(), text.split('\n').count());
        assert!(styles[2].is_empty());
        for (line, styles) in text.split('\n').zip(&styles) {
            let drawn = line.replace('\t', "    ");
            let mut end = 0;
            for (range, _) in styles {
                assert!(range.start >= end, "{drawn}");
                assert!(drawn.get(range.clone()).is_some(), "{drawn} {range:?}");
                end = range.end;
            }
        }
        // Without colors, or with those of a longer line, there is still text.
        let half = Half::new((9, Vec::new()), &styles);
        assert_eq!((half.text.as_ref(), half.styles.len()), (" ", 0));
    }
}
