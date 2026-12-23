//! Finds names from a few of their letters.

/// How well a name fits what was typed, higher is better, and which of its
/// characters matched as byte offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    pub positions: Vec<usize>,
}

/// Every typed character has to appear in the name, in the same order. The
/// case doesn't matter. Starts of words and characters in a row count more:
/// `oi` finds `order_items` before `coin`.
pub fn fuzzy(typed: &str, name: &str) -> Option<Match> {
    if typed.is_empty() {
        return Some(Match {
            score: 0,
            positions: Vec::new(),
        });
    }
    // Most names don't match, so find that out first.
    if !is_within(typed, name) {
        return None;
    }
    let chars: Vec<(usize, char)> = name.char_indices().collect();
    let typed: Vec<char> = typed.chars().collect();
    let starts_word = |ix: usize| {
        let Some((_, before)) = ix.checked_sub(1).map(|ix| chars[ix]) else {
            return true;
        };
        let c = chars[ix].1;
        (!before.is_alphanumeric() && c.is_alphanumeric())
            || (before.is_lowercase() && c.is_uppercase())
            || (!before.is_numeric() && c.is_numeric())
    };
    let whole = |from: usize| {
        let rest = &chars[from..];
        rest.len() >= typed.len() && rest.iter().zip(&typed).all(|(a, b)| same(a.1, *b))
    };
    // In a row is best, preferably at the start of a word.
    let row = match whole(0) {
        true => Some(0),
        false => (1..chars.len())
            .filter(|ix| whole(*ix))
            .max_by_key(|ix| (starts_word(*ix), std::cmp::Reverse(*ix))),
    };
    let (score, matched): (i32, Vec<usize>) = if let Some(from) = row {
        let base = match (from, starts_word(from)) {
            (0, _) if chars.len() == typed.len() => 1000,
            (0, _) => 800,
            (_, true) => 600,
            _ => 300,
        };
        (base, (from..from + typed.len()).collect())
    } else {
        let initials = pick(&chars, &typed, starts_word);
        match initials {
            Some(matched) => (500, matched),
            None => (100, pick(&chars, &typed, |_| false)?),
        }
    };
    let length = i32::try_from(chars.len().min(90)).unwrap_or(90);
    let gaps = matched.windows(2).filter(|pair| pair[1] != pair[0] + 1);
    let gaps = i32::try_from(gaps.count().min(9)).unwrap_or(9);
    Some(Match {
        score: score - length / 2 - gaps * 5,
        positions: matched.into_iter().map(|ix| chars[ix].0).collect(),
    })
}

fn same(a: char, b: char) -> bool {
    match a.is_ascii() && b.is_ascii() {
        true => a.eq_ignore_ascii_case(&b),
        false => a == b || a.to_lowercase().eq(b.to_lowercase()),
    }
}

fn is_within(typed: &str, name: &str) -> bool {
    let mut name = name.chars();
    typed.chars().all(|c| name.any(|other| same(c, other)))
}

/// Finds the typed characters from left to right. With `starts_word`, each one
/// has to follow the last or start a word.
fn pick(
    chars: &[(usize, char)],
    typed: &[char],
    starts_word: impl Fn(usize) -> bool,
) -> Option<Vec<usize>> {
    let strict = starts_word(0);
    let mut matched: Vec<usize> = Vec::with_capacity(typed.len());
    for c in typed {
        let from = matched.last().map_or(0, |ix| ix + 1);
        let next = (from..chars.len()).find(|ix| {
            same(chars[*ix].1, *c)
                && (!strict || starts_word(*ix) || (*ix == from && !matched.is_empty()))
        })?;
        matched.push(next);
    }
    Some(matched)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn best<'a>(typed: &str, names: &[&'a str]) -> Vec<&'a str> {
        let mut found: Vec<_> = names
            .iter()
            .filter_map(|name| Some((fuzzy(typed, name)?.score, *name)))
            .collect();
        found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        found.into_iter().map(|(_, name)| name).collect()
    }

    #[test]
    fn ranks_by_how_close_it_is() {
        assert_eq!(
            best(
                "user",
                &["superuser", "app_user", "users", "user", "unsere", "group"]
            ),
            ["user", "users", "app_user", "superuser", "unsere"]
        );
        assert_eq!(
            best("oi", &["coin", "order_items"]),
            ["order_items", "coin"]
        );
        assert_eq!(best("cI", &["orderId", "CustomerId"]), ["CustomerId"]);
    }

    #[test]
    fn tells_what_matched() {
        assert_eq!(fuzzy("oit", "order_items").unwrap().positions, [0, 6, 7]);
        assert_eq!(fuzzy("É", "caféé").unwrap().positions, [3]);
        assert_eq!(fuzzy("", "a").unwrap().positions, [0; 0]);
        assert_eq!(fuzzy("ab", "a"), None);
    }
}
