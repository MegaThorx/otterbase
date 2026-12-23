//! Turning lines into comments and back.

use std::ops::Range;

/// A piece of text to put in place of another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

/// Comments out the lines a selection touches, or brings them back if all of
/// them are comments. Empty lines are left alone. `None` if there is nothing
/// to do. The edit always covers whole lines.
pub fn toggle_comment(sql: &str, selection: Range<usize>) -> Option<Edit> {
    let start = sql[..selection.start].rfind('\n').map_or(0, |at| at + 1);
    // A selection that ends at the start of a line doesn't include that line.
    let last = match selection.end > selection.start && sql[..selection.end].ends_with('\n') {
        true => selection.end - 1,
        false => selection.end,
    };
    let end = sql[last..].find('\n').map_or(sql.len(), |at| last + at);
    let lines: Vec<&str> = sql[start..end].split('\n').collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let used = lines.iter().filter(|line| !line.trim().is_empty());
    let column = used.clone().map(|line| indent(line)).min()?;
    let all_comments = used.clone().all(|line| line.trim_start().starts_with("--"));
    let changed = lines.iter().map(|line| {
        if line.trim().is_empty() {
            return (*line).to_owned();
        }
        if !all_comments {
            // White space can be of several bytes, so look for a safe place.
            let at = line.floor_char_boundary(column);
            return format!("{}-- {}", &line[..at], &line[at..]);
        }
        let (space, comment) = line.split_at(indent(line));
        let text = comment.strip_prefix("--").unwrap_or(comment);
        format!("{space}{}", text.strip_prefix(' ').unwrap_or(text))
    });
    Some(Edit {
        range: start..end,
        text: changed.collect::<Vec<_>>().join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toggled(sql: &str, selection: Range<usize>) -> String {
        let mut out = sql.to_owned();
        if let Some(edit) = toggle_comment(sql, selection) {
            out.replace_range(edit.range, &edit.text);
        }
        out
    }

    #[test]
    fn there_and_back() {
        let sql = "select 1\n  where é\n\n    and b\nfrom x";
        let all = toggled(sql, 0..sql.len());
        assert_eq!(all, "-- select 1\n--   where é\n\n--     and b\n-- from x");
        assert_eq!(toggled(&all, 0..all.len()), sql);
        assert_eq!(
            toggled(sql, 12..12),
            "select 1\n  -- where é\n\n    and b\nfrom x"
        );
    }

    #[test]
    fn odd_places() {
        assert_eq!(toggled("a\nb\n", 0..2), "-- a\nb\n");
        assert_eq!(toggled("a\nb", 3..3), "a\n-- b");
        assert_eq!(toggled("--a\n-- b", 0..8), "a\nb");
        assert_eq!(toggled("-- a\nb", 0..6), "-- -- a\n-- b");
        assert_eq!(toggle_comment("", 0..0), None);
        assert_eq!(toggle_comment("a\n\n", 2..2), None);
    }
}
