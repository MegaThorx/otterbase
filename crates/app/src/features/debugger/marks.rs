//! What stands beside the lines of the code.

use std::{cell::RefCell, collections::BTreeSet, ops::Range, rc::Rc};

use gpui_kit::{
    App, Hsla,
    assets::IconName,
    component::input::{LineDecoration, LineDecorationProvider},
};

use crate::ui::ActiveLook as _;

/// Lines count from 1.
#[derive(Debug, Default)]
pub struct Marked {
    pub breakpoints: BTreeSet<usize>,
    /// Where it stands.
    pub current: Option<usize>,
    /// The call in a routine further out, whose variables are on show.
    pub caller: Option<usize>,
    pub error: Option<usize>,
}

impl Marked {
    /// The line that matters now, and its color. The editor paints the line of
    /// the cursor over the bands below, so its text is marked as well.
    pub fn standing(&self, cx: &App) -> Option<(usize, Hsla)> {
        let look = *cx.look();
        let error = self.error.map(|line| (line, look.danger.opacity(0.3)));
        let current = self.current.map(|line| (line, look.changed));
        let caller = self.caller.map(|line| (line, look.success.opacity(0.3)));
        error.or(current).or(caller)
    }
}

#[derive(Clone, Default)]
pub struct Marks(pub Rc<RefCell<Marked>>);

impl LineDecorationProvider for Marks {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let marked = self.0.borrow();
        let look = *cx.look();
        let of = |row: usize| {
            let line = Some(row + 1);
            let has_breakpoint = marked.breakpoints.contains(&(row + 1));
            let (icon, color) = if marked.error == line {
                (IconName::CircleX, look.danger)
            } else if marked.current == line {
                (IconName::ArrowRight, look.warning)
            } else if marked.caller == line {
                (IconName::CornerDownRight, look.success)
            } else if has_breakpoint {
                (IconName::CircleDot, look.danger)
            } else {
                return None;
            };
            // A breakpoint shows by its color where another mark stands.
            let dot = if has_breakpoint { look.danger } else { color };
            let band = match marked.current == line && marked.error != line {
                true => look.changed,
                false => color.opacity(0.12),
            };
            let line = LineDecoration::new(row).with_background(band);
            Some(line.with_gutter_icon(icon.path(), dot))
        };
        rows.filter_map(of).collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

/// Where the text of a line is, without the space around it.
pub fn words(text: &str, line: usize) -> Option<Range<usize>> {
    let whole = text.split_inclusive('\n').nth(line.checked_sub(1)?)?;
    let before = whole.as_ptr() as usize - text.as_ptr() as usize;
    let words = whole.trim();
    let start = before + whole.len() - whole.trim_start().len();
    (!words.is_empty()).then(|| start..start + words.len())
}

#[cfg(test)]
mod tests {
    use super::words;

    #[test]
    fn finds_the_words_of_a_line() {
        let text = "\nbegin\n  täglich();  \r\n\nend";
        let of = |line| words(text, line).map(|range| &text[range]);
        assert_eq!(of(2), Some("begin"));
        assert_eq!(of(3), Some("täglich();"));
        assert_eq!(of(5), Some("end"));
        assert_eq!([of(0), of(1), of(4), of(6)], [None; 4]);
    }
}
