//! Finds addresses in what a program wrote.

use std::ops::Range;

const SCHEMES: [&str; 2] = ["https://", "http://"];

/// Whether an address may be opened. A program can name any, and some would
/// start other programs.
pub fn is_safe(uri: &str) -> bool {
    SCHEMES.iter().any(|scheme| uri.starts_with(scheme)) && !uri.chars().any(char::is_control)
}

/// The address around a character.
pub fn find(chars: &[char], at: usize) -> Option<Range<usize>> {
    let starts = (0..chars.len()).filter(|ix| {
        let rest = &chars[*ix..];
        SCHEMES.iter().any(|scheme| {
            rest.len() > scheme.len() && scheme.chars().zip(rest).all(|(a, b)| a == *b)
        })
    });
    for start in starts.take_while(|start| *start <= at) {
        let end = chars[start..]
            .iter()
            .position(|c| c.is_whitespace() || c.is_control() || "<>\"`{}|\\^│".contains(*c));
        let mut end = end.map_or(chars.len(), |length| start + length);
        while end > start {
            let is_open = |open: char, close: char| {
                let count =
                    |wanted: char| chars[start..end].iter().filter(|c| **c == wanted).count();
                chars[end - 1] == close && count(close) > count(open)
            };
            let is_mark = ".,;:!?'".contains(chars[end - 1]);
            if !is_mark && !is_open('(', ')') && !is_open('[', ']') {
                break;
            }
            end -= 1;
        }
        if (start..end).contains(&at) {
            return Some(start..end);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str, at: usize) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        find(&chars, at).map(|range| chars[range].iter().collect())
    }

    #[test]
    fn finds_the_address_and_no_more() {
        let text = "See https://a.org/b_(c). (http://x.y/z) http://";
        assert_eq!(found(text, 0), None);
        assert_eq!(found(text, 6).unwrap(), "https://a.org/b_(c)");
        assert_eq!(found(text, 23), None);
        assert_eq!(found(text, 30).unwrap(), "http://x.y/z");
        assert_eq!(found(text, 42), None);
    }

    #[test]
    fn only_opens_web_addresses() {
        assert!(is_safe("https://otterbase.dev"));
        assert!(!is_safe("file:///etc/passwd"));
        assert!(!is_safe("javascript:alert(1)"));
    }
}
