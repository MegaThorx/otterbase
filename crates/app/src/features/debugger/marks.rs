//! What stands beside the lines of the code.

use std::{cell::RefCell, collections::BTreeSet, ops::Range, rc::Rc};

use gpui_kit::{
    App,
    assets::IconName,
    component::{
        ActiveTheme as _,
        input::{LineDecoration, LineDecorationProvider},
    },
};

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

#[derive(Clone, Default)]
pub struct Marks(pub Rc<RefCell<Marked>>);

impl LineDecorationProvider for Marks {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let marked = self.0.borrow();
        let theme = cx.theme();
        let of = |row: usize| {
            let line = Some(row + 1);
            let has_breakpoint = marked.breakpoints.contains(&(row + 1));
            let (icon, color) = if marked.error == line {
                (IconName::CircleX, theme.danger)
            } else if marked.current == line {
                (IconName::ArrowRight, theme.warning)
            } else if marked.caller == line {
                (IconName::CornerDownRight, theme.success)
            } else if has_breakpoint {
                (IconName::CircleDot, theme.danger)
            } else {
                return None;
            };
            // A breakpoint on the current line still has to show.
            let icon = match has_breakpoint && marked.error != line {
                true => IconName::CircleDot,
                false => icon,
            };
            let dot = if has_breakpoint { theme.danger } else { color };
            let strength = if marked.current == line { 0.22 } else { 0.12 };
            let line = LineDecoration::new(row).with_background(color.opacity(strength));
            Some(line.with_gutter_icon(icon.path(), dot))
        };
        rows.filter_map(of).collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}
