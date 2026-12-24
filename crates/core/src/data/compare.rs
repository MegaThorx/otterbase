//! Puts values in order the way their type orders them, given only their text.

use std::cmp::Ordering;

use super::Decimal;
use crate::TypeCategory;

/// A value made ready for many comparisons.
#[derive(Debug, Clone, PartialEq)]
pub enum SortKey<'a> {
    /// The approximate number decides most cases, the text the close ones.
    Number(f64, &'a str),
    /// Microseconds since year 0, then the text.
    Time(i128, &'a str),
    Text(&'a str),
}

impl<'a> SortKey<'a> {
    pub fn new(category: TypeCategory, text: &'a str) -> Self {
        let key = match category {
            TypeCategory::Number => number(text).map(|number| Self::Number(number, text)),
            TypeCategory::DateTime => time(text).map(|time| Self::Time(time, text)),
            _ => None,
        };
        key.unwrap_or(Self::Text(text))
    }

    /// Whether this is what the type is about, not only some text.
    pub fn is_typed(&self) -> bool {
        !matches!(self, Self::Text(_))
    }

    fn rank(&self) -> u8 {
        match self {
            Self::Number(..) => 0,
            Self::Time(..) => 1,
            Self::Text(_) => 2,
        }
    }
}

impl Eq for SortKey<'_> {}

impl PartialOrd for SortKey<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SortKey<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Number(a, a_text), Self::Number(b, b_text)) => {
                // `total_cmp` puts NaN last, as Postgres does.
                match a == b {
                    true if a_text != b_text => exact(a_text, b_text),
                    true => Ordering::Equal,
                    false => a.total_cmp(b),
                }
            }
            (Self::Time(a, _), Self::Time(b, _)) => a.cmp(b),
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

fn exact(a: &str, b: &str) -> Ordering {
    match (a.parse::<Decimal>(), b.parse::<Decimal>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        _ => Ordering::Equal,
    }
}

fn number(text: &str) -> Option<f64> {
    match text {
        "NaN" => Some(f64::NAN),
        "Infinity" => Some(f64::INFINITY),
        "-Infinity" => Some(f64::NEG_INFINITY),
        _ => {
            let first = text
                .bytes()
                .find(|byte| !matches!(byte, b'-' | b'+' | b'.'))?;
            first.is_ascii_digit().then(|| text.parse().ok()).flatten()
        }
    }
}

/// The number that puts moments, days, and times of day in order.
pub(crate) fn instant(text: &str) -> Option<i128> {
    time(text)
}

/// Reads `2026-01-31`, `12:30:00.5`, both together, an offset such as `+05:30`,
/// and ` BC`. Everything else gives `None`.
fn time(text: &str) -> Option<i128> {
    match text {
        "infinity" => return Some(i128::MAX),
        "-infinity" => return Some(i128::MIN),
        _ => {}
    }
    let (text, before_christ) = match text.strip_suffix(" BC") {
        Some(text) => (text, true),
        None => (text, false),
    };
    let (date, clock) = match text.split_once([' ', 'T']) {
        Some((date, clock)) => (Some(date), Some(clock)),
        None if text.contains(':') => (None, Some(text)),
        None => (Some(text), None),
    };
    let days = match date {
        Some(date) => {
            let mut parts = date.split('-').map(|part| part.parse::<i64>().ok());
            let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
            if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
                return None;
            }
            days(if before_christ { 1 - year } else { year }, month, day)
        }
        None => 0,
    };
    let micros = clock.map_or(Some(0), clock_micros)?;
    Some(i128::from(days) * 86_400_000_000 + micros)
}

fn clock_micros(clock: &str) -> Option<i128> {
    let zone = clock.find(['+', '-']);
    let (clock, offset) = clock.split_at(zone.unwrap_or(clock.len()));
    let (seconds, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let mut micros = i128::from(sexagesimal(seconds)?) * 1_000_000;
    if !fraction.is_empty() {
        let digits: String = fraction.chars().chain("000000".chars()).take(6).collect();
        micros += digits.parse::<i128>().ok()?;
    }
    if offset.len() > 1 {
        let seconds = i128::from(sexagesimal(&offset[1..])?) * 1_000_000;
        micros -= if offset.starts_with('-') {
            -seconds
        } else {
            seconds
        };
    }
    Some(micros)
}

/// `5`, `05:30`, or `05:30:15` in seconds, if the first part counts hours.
fn sexagesimal(text: &str) -> Option<i64> {
    let mut parts = text.split(':').map(|part| part.parse::<i64>());
    let mut total = 0;
    for unit in [3600, 60, 1] {
        match parts.next() {
            Some(part) => total += part.ok()? * unit,
            None => break,
        }
    }
    parts.next().is_none().then_some(total)
}

/// Days since the first of March of year 0, in the Gregorian calendar.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let month = (month + 9) % 12;
    let leap = year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    365 * year + leap + (month * 306 + 5) / 10 + day - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ascending(category: TypeCategory, values: &[&str]) {
        for pair in values.windows(2) {
            let keys = [pair[0], pair[1]].map(|text| SortKey::new(category, text));
            assert!(keys[0].is_typed(), "{keys:?}");
            assert_eq!(keys[0].cmp(&keys[1]), Ordering::Less, "{pair:?}");
            assert_eq!(keys[1].cmp(&keys[0]), Ordering::Greater, "{pair:?}");
        }
    }

    #[test]
    fn numbers() {
        ascending(
            TypeCategory::Number,
            &[
                "-Infinity",
                "-10",
                "-9.5",
                "0",
                "1e-7",
                "9",
                "10",
                "9007199254740992",
                "9007199254740993",
                "1e+20",
                "Infinity",
                "NaN",
            ],
        );
        let key = |text| SortKey::new(TypeCategory::Number, text);
        assert_eq!(key("1.0").cmp(&key("1.00")), Ordering::Equal);
        assert!(!key("$1.00").is_typed());
    }

    #[test]
    fn times() {
        ascending(
            TypeCategory::DateTime,
            &[
                "-infinity",
                "0044-03-15 BC",
                "0001-01-01",
                "1999-12-31 23:59:59.999999",
                "2000-01-01",
                "2000-02-29",
                "2000-03-01 00:00:00",
                "2026-10-25 02:30:00+02",
                "2026-10-25 02:15:00+01",
                "2026-10-25 02:15:00.5+01",
                "10000-01-01",
                "infinity",
            ],
        );
        ascending(
            TypeCategory::DateTime,
            &[
                "00:00:00",
                "10:00:00+05:30",
                "09:30:00",
                "10:00:00",
                "24:00:00",
            ],
        );
    }
}
