//! Two texts next to each other, with what changed in them.

use std::ops::Range;

/// A line of both texts, or of one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub kind: LineKind,
    /// The number of the line, counted from 1, and its pieces.
    pub left: Option<(usize, Vec<Piece>)>,
    pub right: Option<(usize, Vec<Piece>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Same,
    Changed,
    /// Only on the left.
    Removed,
    /// Only on the right.
    Added,
}

/// Some characters of a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub changed: bool,
}

/// Larger texts are compared as a whole instead.
const MAX_CELLS: usize = 16_000_000;

/// Pairs the lines of two texts, and marks the words that differ.
pub fn side_by_side(left: &str, right: &str) -> Vec<Line> {
    let (a, b): (Vec<_>, Vec<_>) = (left.lines().collect(), right.lines().collect());
    let mut lines = Vec::new();
    let plain = |number: usize, text: &str| {
        let piece = Piece {
            text: text.to_owned(),
            changed: false,
        };
        Some((number + 1, vec![piece]))
    };
    for (old, new, same) in runs(&a, &b) {
        if same {
            for (old, new) in old.zip(new) {
                lines.push(Line {
                    kind: LineKind::Same,
                    left: plain(old, a[old]),
                    right: plain(new, b[new]),
                });
            }
            continue;
        }
        let both = old.len().min(new.len());
        for step in 0..old.len().max(new.len()) {
            let (l, r) = (old.start + step, new.start + step);
            lines.push(if step < both {
                let (left, right) = words(a[l], b[r]);
                Line {
                    kind: LineKind::Changed,
                    left: Some((l + 1, left)),
                    right: Some((r + 1, right)),
                }
            } else if step < old.len() {
                Line {
                    kind: LineKind::Removed,
                    left: plain(l, a[l]),
                    right: None,
                }
            } else {
                Line {
                    kind: LineKind::Added,
                    left: None,
                    right: plain(r, b[r]),
                }
            });
        }
    }
    lines
}

/// Two versions of one line.
fn words(left: &str, right: &str) -> (Vec<Piece>, Vec<Piece>) {
    let split = |text: &str| -> Vec<String> {
        let mut words: Vec<String> = Vec::new();
        let mut before = None;
        for c in text.chars() {
            let class = match c {
                c if c.is_alphanumeric() || c == '_' => 0,
                c if c.is_whitespace() => 1,
                _ => 2,
            };
            match words.last_mut() {
                Some(word) if before == Some(class) && class != 2 => word.push(c),
                _ => words.push(c.to_string()),
            }
            before = Some(class);
        }
        words
    };
    let (a, b) = (split(left), split(right));
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let push = |pieces: &mut Vec<Piece>, words: &[String], changed| {
        if words.is_empty() {
            return;
        }
        let text = words.concat();
        match pieces.last_mut() {
            Some(piece) if piece.changed == changed => piece.text += &text,
            _ => pieces.push(Piece { text, changed }),
        }
    };
    for (old, new, same) in runs(&a, &b) {
        push(&mut left, &a[old], !same);
        push(&mut right, &b[new], !same);
    }
    (left, right)
}

/// Ranges of both that are the same or not, in turns.
fn runs<T: PartialEq>(a: &[T], b: &[T]) -> Vec<(Range<usize>, Range<usize>, bool)> {
    let start = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let rest = a[start..].iter().rev().zip(b[start..].iter().rev());
    let end = rest.take_while(|(a, b)| a == b).count();
    let (a_end, b_end) = (a.len() - end, b.len() - end);
    let (rows, columns) = (a_end - start, b_end - start);
    let mut found: Vec<(Range<usize>, Range<usize>, bool)> = Vec::new();
    let mut add = |old: Range<usize>, new: Range<usize>, same| {
        if old.is_empty() && new.is_empty() {
            return;
        }
        match found.last_mut() {
            Some(last) if last.2 == same => (last.0.end, last.1.end) = (old.end, new.end),
            _ => found.push((old, new, same)),
        }
    };
    add(0..start, 0..start, true);
    if rows == 0 || columns == 0 || rows * columns > MAX_CELLS {
        add(start..a_end, start..b_end, false);
    } else {
        // How much the rests have in common, from each place on.
        let width = columns + 1;
        let mut common = vec![0u32; (rows + 1) * width];
        for row in (0..rows).rev() {
            for column in (0..columns).rev() {
                common[row * width + column] = match a[start + row] == b[start + column] {
                    true => common[(row + 1) * width + column + 1] + 1,
                    false => {
                        common[(row + 1) * width + column].max(common[row * width + column + 1])
                    }
                };
            }
        }
        let (mut row, mut column) = (0, 0);
        while row < rows || column < columns {
            let (l, r) = (start + row, start + column);
            if row < rows && column < columns && a[l] == b[r] {
                add(l..l + 1, r..r + 1, true);
                (row, column) = (row + 1, column + 1);
            } else if column == columns
                || (row < rows
                    && common[(row + 1) * width + column] >= common[row * width + column + 1])
            {
                add(l..l + 1, r..r, false);
                row += 1;
            } else {
                add(l..l, r..r + 1, false);
                column += 1;
            }
        }
    }
    add(a_end..a.len(), b_end..b.len(), true);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(left: &str, right: &str) -> Vec<LineKind> {
        side_by_side(left, right).iter().map(|l| l.kind).collect()
    }

    #[test]
    fn lines_are_paired() {
        use LineKind::*;
        assert_eq!(kinds("a\nb\nc", "a\nx\nc"), [Same, Changed, Same]);
        assert_eq!(kinds("a\nc", "a\nb\nc"), [Same, Added, Same]);
        assert_eq!(kinds("a\nb\nc", "a\nc"), [Same, Removed, Same]);
        assert_eq!(kinds("", "a"), [Added]);
        assert_eq!(kinds("", ""), []);
        assert_eq!(kinds("a\nb", "a\nb"), [Same, Same]);
    }

    #[test]
    fn words_are_marked() {
        let lines = side_by_side("name varchar(10) not null", "name varchar(20) not null");
        let marked = |side: &Option<(usize, Vec<Piece>)>| -> Vec<String> {
            let (_, pieces) = side.as_ref().unwrap();
            let changed = pieces.iter().filter(|piece| piece.changed);
            changed.map(|piece| piece.text.clone()).collect()
        };
        assert_eq!(marked(&lines[0].left), ["10"]);
        assert_eq!(marked(&lines[0].right), ["20"]);
    }

    #[test]
    fn nothing_gets_lost() {
        let left = "a é\nb\n\nc d e\nf";
        let right = "a è x\n\nc e\ng\nh";
        let lines = side_by_side(left, right);
        let text = |is_left: bool| {
            let lines = lines.iter().filter_map(|line| match is_left {
                true => line.left.as_ref(),
                false => line.right.as_ref(),
            });
            let lines =
                lines.map(|(_, pieces)| pieces.iter().map(|p| p.text.as_str()).collect::<String>());
            lines.collect::<Vec<_>>().join("\n")
        };
        assert_eq!(text(true), left);
        assert_eq!(text(false), right);
    }
}
