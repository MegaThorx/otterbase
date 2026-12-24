//! Text that matches a regular expression.

use regex_syntax::hir::{Class, Hir, HirKind};

use super::random::Random;

/// How often something is repeated that has no upper limit.
const MORE: u32 = 8;

#[derive(Debug, Clone)]
pub struct Pattern(Hir);

impl Pattern {
    pub fn new(regex: &str) -> Result<Self, String> {
        let hir = regex_syntax::parse(regex).map_err(|error| {
            let error = error.to_string();
            let reason = error.lines().last().unwrap_or_default();
            let reason = reason.trim_start_matches("error: ");
            format!("“{regex}” isn't a valid pattern: {reason}.")
        })?;
        Ok(Self(hir))
    }

    pub fn write(&self, random: &mut Random, out: &mut String) {
        write(&self.0, random, out);
    }
}

fn write(hir: &Hir, random: &mut Random, out: &mut String) {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => {}
        HirKind::Literal(literal) => out.push_str(&String::from_utf8_lossy(&literal.0)),
        HirKind::Class(class) => out.extend(character(class, random)),
        HirKind::Repetition(repetition) => {
            let max = repetition
                .max
                .unwrap_or(repetition.min.saturating_add(MORE));
            let extra = random.below(u64::from(max - repetition.min) + 1);
            for _ in 0..u64::from(repetition.min) + extra {
                write(&repetition.sub, random, out);
            }
        }
        HirKind::Capture(capture) => write(&capture.sub, random, out),
        HirKind::Concat(parts) => parts.iter().for_each(|part| write(part, random, out)),
        HirKind::Alternation(parts) => write(random.of(parts), random, out),
    }
}

fn character(class: &Class, random: &mut Random) -> Option<char> {
    let ranges: Vec<(u32, u32)> = match class {
        Class::Unicode(class) => {
            let ranges = class.ranges().iter();
            ranges
                .map(|range| (range.start().into(), range.end().into()))
                .collect()
        }
        Class::Bytes(class) => {
            let ranges = class.ranges().iter();
            ranges
                .map(|range| (range.start().into(), range.end().into()))
                .collect()
        }
    };
    // What can be typed, if the class has any of it.
    let plain = ranges
        .iter()
        .map(|(start, end)| ((*start).max(0x20), (*end).min(0x7e)));
    let plain: Vec<_> = plain.filter(|(start, end)| start <= end).collect();
    let ranges = if plain.is_empty() { ranges } else { plain };
    let size = |(start, end): &(u32, u32)| u64::from(end - start) + 1;
    let mut at = random.below(ranges.iter().map(size).sum());
    for range in &ranges {
        if at < size(range) {
            // Between the ranges of a class, nothing is left out.
            return char::from_u32(range.0 + at as u32);
        }
        at -= size(range);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_what_was_asked_for() {
        let mut random = Random::new(1, 2, 3, 4);
        let mut write = |regex: &str| {
            let mut out = String::new();
            Pattern::new(regex).unwrap().write(&mut random, &mut out);
            out
        };
        let code = write("^[A-Z]{3}-\\d{4}$");
        assert_eq!(code.len(), 8);
        assert!(code[..3].bytes().all(|b| b.is_ascii_uppercase()), "{code}");
        assert!(code[4..].bytes().all(|b| b.is_ascii_digit()), "{code}");
        assert!(["a", "bc"].contains(&&*write("(a|bc)")));
        assert!(write(".*").len() <= 8);
        assert!(Pattern::new("[a").is_err());
        assert!(Pattern::new("(?=a)").is_err());
    }
}
