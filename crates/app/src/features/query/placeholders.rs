//! Places in an inserted snippet that are filled in one after another.

use std::ops::Range;

use gpui_kit::{
    component::{
        ActiveTheme as _,
        input::{EditorState, RangeDecoration, RangeDecorationCollection},
    },
    *,
};

/// Turns `${name}` into `name` and says where it stands. Equal names belong
/// together. `${cursor}` stands for nothing and comes last.
pub fn expand(sql: &str) -> (String, Vec<Vec<Range<usize>>>) {
    let mut text = String::with_capacity(sql.len());
    let mut stops: Vec<(&str, Vec<Range<usize>>)> = Vec::new();
    let mut rest = sql;
    while let Some(start) = rest.find("${") {
        let Some(length) = rest[start..].find('}') else {
            break;
        };
        let name = rest[start + 2..start + length].trim();
        text.push_str(&rest[..start]);
        rest = &rest[start + length + 1..];
        let from = text.len();
        if name != "cursor" {
            text.push_str(name);
        }
        let range = from..text.len();
        match stops.iter_mut().find(|(other, _)| *other == name) {
            Some((_, ranges)) => ranges.push(range),
            None => stops.push((name, vec![range])),
        }
    }
    text.push_str(rest);
    stops.sort_by_key(|(name, _)| *name == "cursor");
    (text, stops.into_iter().map(|(_, ranges)| ranges).collect())
}

/// The places that weren't visited yet, kept up to date while the user types.
#[derive(Default)]
pub struct Placeholders {
    waiting: Vec<RangeDecorationCollection>,
    /// Where to go in the end. An empty range can't be kept by a decoration,
    /// so this counts from the end of the text.
    last: Option<usize>,
    /// The whole snippet: its start, and how far its end is from the end of
    /// the text.
    area: (usize, usize),
}

impl Placeholders {
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty() && self.last.is_none()
    }

    /// Starts with the snippet that stands at `start`, and selects its first
    /// place.
    pub fn begin(
        &mut self,
        start: usize,
        stops: Vec<Vec<Range<usize>>>,
        editor: &Entity<EditorState>,
        cx: &mut App,
    ) {
        self.clear(cx);
        let color = cx.theme().primary.opacity(0.5);
        editor.update(cx, |editor, cx| {
            let length = editor.text().len();
            self.area = (start, length.saturating_sub(editor.cursor()));
            for ranges in stops {
                if ranges.iter().all(Range::is_empty) {
                    self.last = ranges.first().map(|range| length - start - range.start);
                    continue;
                }
                let marks = ranges.into_iter().map(|range| {
                    RangeDecoration::new(start + range.start..start + range.end).with_color(color)
                });
                let marks = editor.create_range_decorations_collection(marks.collect(), cx);
                self.waiting.push(marks);
            }
        });
        self.next(editor, cx);
    }

    /// Goes to the next place. `false` if there was none.
    pub fn next(&mut self, editor: &Entity<EditorState>, cx: &mut App) -> bool {
        while !self.waiting.is_empty() {
            let marks = self.waiting.remove(0);
            let ranges = marks.get_ranges(cx);
            marks.dispose(cx);
            if !ranges.is_empty() {
                let ranges: Vec<_> = ranges.into_iter().map(|range| (range, false)).collect();
                editor.update(cx, |editor, cx| editor.set_selections(ranges, cx));
                return true;
            }
        }
        if let Some(from_end) = self.last.take() {
            editor.update(cx, |editor, cx| {
                let at = editor.text().len().saturating_sub(from_end);
                editor.set_selected_range(at..at, cx);
            });
            return true;
        }
        false
    }

    /// Ends once the cursor is somewhere else, so that Tab is Tab again.
    pub fn moved(&mut self, cursor: usize, length: usize, cx: &mut App) {
        let (start, after) = self.area;
        if !self.is_empty() && !(start..=length.saturating_sub(after)).contains(&cursor) {
            self.clear(cx);
        }
    }

    pub fn clear(&mut self, cx: &mut App) {
        for marks in self.waiting.drain(..) {
            marks.dispose(cx);
        }
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::expand;

    #[test]
    fn finds_the_places() {
        let (text, stops) = expand("select ${a}é${cursor} from ${t} where ${ a } = 1");
        assert_eq!(text, "select aé from t where a = 1");
        let stops: Vec<_> = stops.into_iter().flatten().collect();
        assert_eq!(stops, [7..8, 24..25, 16..17, 10..10]);
        assert_eq!(expand("select ${a").0, "select ${a");
        assert_eq!(expand("select 1"), ("select 1".into(), vec![]));
    }
}
