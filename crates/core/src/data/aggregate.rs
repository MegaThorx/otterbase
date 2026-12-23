use std::collections::HashSet;

use super::{Decimal, SortKey};
use crate::TypeCategory;

/// Digits an average may have beyond those of the values.
const AVERAGE_PLACES: u32 = 10;

/// What a set of values adds up to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    /// All values, NULL included.
    pub cells: u64,
    pub nulls: u64,
    /// Different values, leaving out NULL.
    pub distinct: u64,
    /// How many of the values are numbers.
    pub numbers: u64,
    /// Exact. `None` if there is no number, or one is `NaN` or infinite.
    pub sum: Option<Decimal>,
    /// The sum divided by `numbers`, rounded to at most 10 more digits than
    /// the values have.
    pub average: Option<Decimal>,
    /// `None` if the values are of kinds that can't be compared.
    pub min: Option<String>,
    pub max: Option<String>,
}

/// Collects values for a [`Summary`]. NULL counts but takes no part otherwise,
/// as in SQL.
#[derive(Debug)]
pub struct Summarizer<'a> {
    summary: Summary,
    seen: HashSet<&'a str>,
    /// The sum of the numbers that fit, at `scale` digits after the point.
    /// Almost all do, which saves allocating for each of them.
    small: i128,
    scale: u32,
    large: Decimal,
    endless: bool,
    extremes: Option<(SortKey<'a>, SortKey<'a>)>,
    category: Option<TypeCategory>,
    mixed: bool,
}

impl Default for Summarizer<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> Summarizer<'a> {
    pub fn new() -> Self {
        Self {
            summary: Summary::default(),
            seen: HashSet::new(),
            small: 0,
            scale: 0,
            large: Decimal::default(),
            endless: false,
            extremes: None,
            category: None,
            mixed: false,
        }
    }

    pub fn add(&mut self, category: TypeCategory, value: Option<&'a str>) {
        self.summary.cells += 1;
        let Some(text) = value else {
            self.summary.nulls += 1;
            return;
        };
        self.seen.insert(text);
        if *self.category.get_or_insert(category) != category {
            self.mixed = true;
        }
        if category == TypeCategory::Number {
            self.add_number(text);
        }
        if self.mixed {
            return;
        }
        let key = SortKey::new(category, text);
        match &mut self.extremes {
            Some((min, max)) => {
                if key < *min {
                    *min = key;
                } else if key > *max {
                    *max = key;
                }
            }
            None => self.extremes = Some((key.clone(), key)),
        }
    }

    fn add_number(&mut self, text: &str) {
        if let Some((digits, scale)) = small_number(text) {
            if scale > self.scale {
                self.settle();
                self.scale = scale;
            }
            let digits = i128::from(digits) * 10i128.pow(self.scale - scale);
            if let Some(sum) = self.small.checked_add(digits) {
                self.small = sum;
            } else {
                self.settle();
                self.small = digits;
            }
        } else if let Ok(number) = text.parse() {
            self.large.add(&number);
        } else if matches!(text, "NaN" | "Infinity" | "-Infinity") {
            self.endless = true;
        } else {
            // An amount of money, which only the server can read.
            return;
        }
        self.summary.numbers += 1;
    }

    fn settle(&mut self) {
        self.large.add(&Decimal::new(self.small, self.scale));
        self.small = 0;
    }

    pub fn finish(mut self) -> Summary {
        self.settle();
        let mut summary = self.summary;
        summary.distinct = self.seen.len() as u64;
        if summary.numbers > 0 && !self.endless {
            let average = self.large.divide(summary.numbers, AVERAGE_PLACES);
            summary.average = Some(average.trimmed());
            summary.sum = Some(self.large);
        }
        if let (Some((min, max)), false) = (self.extremes, self.mixed) {
            let text = |key| match key {
                SortKey::Number(_, text) | SortKey::Time(_, text) | SortKey::Text(text) => text,
            };
            summary.min = Some(text(min).to_owned());
            summary.max = Some(text(max).to_owned());
        }
        summary
    }
}

/// Up to 18 digits and their number of digits after the point.
fn small_number(text: &str) -> Option<(i64, u32)> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text),
    };
    if digits.is_empty() || digits.len() > 18 {
        return None;
    }
    let (mut number, mut scale) = (0i64, None);
    for byte in digits.bytes() {
        match byte {
            b'0'..=b'9' => {
                number = number * 10 + i64::from(byte - b'0');
                scale = scale.map(|scale: u32| scale + 1);
            }
            b'.' if scale.is_none() => scale = Some(0),
            _ => return None,
        }
    }
    if digits.len() == 1 && scale.is_some() {
        return None;
    }
    Some((if negative { -number } else { number }, scale.unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(category: TypeCategory, values: &[Option<&str>]) -> Summary {
        let mut summarizer = Summarizer::new();
        for value in values {
            summarizer.add(category, *value);
        }
        summarizer.finish()
    }

    #[test]
    fn sums_exactly() {
        let numbers = [
            Some("0.1"),
            Some("0.2"),
            None,
            Some("-0.3"),
            Some("9223372036854775807"),
            Some("9223372036854775807"),
            Some("1e+20"),
            Some("0.2"),
        ];
        let summary = summary(TypeCategory::Number, &numbers);
        assert_eq!(summary.sum.unwrap().to_string(), "118446744073709551614.2");
        assert_eq!((summary.cells, summary.nulls), (8, 1));
        assert_eq!((summary.distinct, summary.numbers), (5, 7));
        assert_eq!(summary.min.as_deref(), Some("-0.3"));
        assert_eq!(summary.max.as_deref(), Some("1e+20"));
    }

    #[test]
    fn averages() {
        let average = |values: &[Option<&str>]| {
            summary(TypeCategory::Number, values)
                .average
                .map(|average| average.to_string())
        };
        assert_eq!(average(&[Some("1"), Some("2")]).as_deref(), Some("1.5"));
        let thirds = average(&[Some("1"), Some("0"), Some("0")]);
        assert_eq!(thirds.as_deref(), Some("0.3333333333"));
        assert_eq!(average(&[Some("1"), Some("NaN")]), None);
        assert_eq!(average(&[None]), None);
        assert_eq!(average(&[Some("$1.00")]), None);
    }

    #[test]
    fn many_large_numbers_do_not_overflow() {
        let mut summarizer = Summarizer::new();
        for _ in 0..1000 {
            summarizer.add(TypeCategory::Number, Some("999999999999999999"));
            summarizer.add(TypeCategory::Number, Some("0.0000000000000001"));
        }
        let sum = summarizer.finish().sum.unwrap().to_string();
        assert_eq!(sum, "999999999999999999000.0000000000001000");
    }

    #[test]
    fn other_types_only_have_extremes() {
        let dates = [
            Some("2026-02-01"),
            Some("0044-03-15 BC"),
            Some("2026-01-31"),
        ];
        let summary = summary(TypeCategory::DateTime, &dates);
        assert_eq!(summary.sum, None);
        assert_eq!(summary.min.as_deref(), Some("0044-03-15 BC"));
        assert_eq!(summary.max.as_deref(), Some("2026-02-01"));
    }

    #[test]
    fn mixed_types_have_no_extremes() {
        let mut summarizer = Summarizer::new();
        summarizer.add(TypeCategory::Number, Some("5"));
        summarizer.add(TypeCategory::Text, Some("a"));
        let summary = summarizer.finish();
        assert_eq!(summary.min, None);
        assert_eq!(summary.sum.unwrap().to_string(), "5");
    }
}
