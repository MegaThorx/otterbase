use std::ops::Range;

use super::Fix;

impl Fix {
    pub(super) fn replace(title: String, range: Range<usize>, text: impl Into<String>) -> Self {
        Self {
            title,
            edits: vec![(range, text.into())],
            cursor: None,
        }
    }

    pub(super) fn insert(title: impl Into<String>, at: usize, text: impl Into<String>) -> Self {
        Self::replace(title.into(), at..at, text)
    }
}

/// The names that are most like a wrong one, the closest first. Names that are
/// too different are left out.
pub fn closest<'a>(wrong: &str, names: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let plain = |name: &str| -> Vec<char> {
        let letters = name.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let wrong = plain(wrong);
    // One mistake in short names, more in long ones.
    let most = (wrong.len() + 1) / 3;
    let mut found: Vec<(usize, &str)> = Vec::new();
    for name in names {
        if name.len().abs_diff(wrong.len()) > most + 4 {
            continue;
        }
        let other = plain(name);
        if other.len().abs_diff(wrong.len()) <= most.max(1) {
            let distance = distance(&wrong, &other);
            if distance <= most {
                found.push((distance, name));
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    found.into_iter().map(|(_, name)| name).take(3).collect()
}

/// How many letters have to be added, removed, replaced, or swapped.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut before: Vec<usize> = Vec::new();
    let mut last: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, y) in b.iter().enumerate() {
            let mut best = (last[j] + usize::from(x != y))
                .min(last[j + 1] + 1)
                .min(row[j] + 1);
            if i > 0 && j > 0 && *x == b[j - 1] && a[i - 1] == *y {
                best = best.min(before[j - 1] + 1);
            }
            row.push(best);
        }
        before = std::mem::replace(&mut last, row);
    }
    last[b.len()]
}
