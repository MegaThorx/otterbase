//! Guesses types and how values are written, from the values.

use std::{ops::ControlFlow, path::Path};

use super::value::{DateOrder, ValueOptions, boolean, date, number};
use crate::{
    dialect::ValueKind,
    transfer::{
        Control, JobError,
        read::{CellKind, InputFormat, Item, read_counted},
    },
};

/// What is known about a column of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileColumn {
    pub name: String,
    pub kind: ValueKind,
    /// Some rows have no value for it.
    pub has_nulls: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guess {
    pub columns: Vec<FileColumn>,
    pub values: ValueOptions,
    pub rows: u64,
    /// The whole file was looked at.
    pub is_whole: bool,
}

const NUMBERS: [(char, Option<char>); 7] = [
    ('.', None),
    ('.', Some(',')),
    (',', None),
    (',', Some('.')),
    (',', Some(' ')),
    ('.', Some(' ')),
    ('.', Some('\'')),
];
const DATES: [DateOrder; 2] = [DateOrder::DayMonthYear, DateOrder::MonthDayYear];

/// Looks at up to `limit` rows.
pub fn guess(
    path: &Path,
    format: &InputFormat,
    limit: u64,
    control: &Control,
) -> Result<Guess, JobError> {
    let mut names = Vec::new();
    let mut seen: Vec<Seen> = Vec::new();
    let mut rows = 0;
    let mut progress = |thousandths| control.progress(|p| p.thousandths = Some(thousandths));
    read_counted(path, format, &mut progress, &mut |item| {
        match item {
            Item::Columns(columns) => {
                names = columns.to_vec();
                seen = columns.iter().map(|_| Seen::default()).collect();
            }
            Item::Row(record) => {
                for (seen, (text, kind)) in seen.iter_mut().zip(record.iter()) {
                    seen.add(text, kind);
                }
                rows += 1;
                if rows % 1024 == 0 {
                    control.check()?;
                }
            }
            Item::Bad { .. } => {}
        }
        Ok(match rows < limit {
            true => ControlFlow::Continue(()),
            false => ControlFlow::Break(()),
        })
    })?;
    // With semicolons between columns, a comma is for decimals.
    let prefers_comma = matches!(format, InputFormat::Csv(csv) if csv.delimiter == ';');
    let values = choose(&seen, prefers_comma);
    let columns = names.into_iter().zip(&seen).map(|(name, seen)| FileColumn {
        name,
        kind: seen.kind(&values),
        has_nulls: seen.nulls > 0,
    });
    Ok(Guess {
        columns: columns.collect(),
        values,
        rows,
        is_whole: rows < limit,
    })
}

/// What all values of a column have in common so far.
#[derive(Debug, Clone)]
struct Seen {
    values: u64,
    nulls: u64,
    boolean: bool,
    /// For each of [`NUMBERS`]: what the values are if they are written so.
    numbers: [Option<Numbers>; NUMBERS.len()],
    /// For each of [`DATES`].
    dates: [bool; DATES.len()],
    with_time: bool,
    with_zone: bool,
    time: bool,
    uuid: bool,
    json: bool,
    /// Dates have slashes, as in the United States.
    slashes: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct Numbers {
    has_fraction: bool,
    has_exponent: bool,
    /// Written out from a computed one, like 0.3333333333333333.
    has_computed: bool,
    /// Has more digits than a computed one could.
    has_long: bool,
    /// The largest whole number, by its size.
    largest: u64,
}

impl Default for Seen {
    fn default() -> Self {
        Self {
            values: 0,
            nulls: 0,
            boolean: true,
            numbers: [Some(Numbers::default()); NUMBERS.len()],
            dates: [true; DATES.len()],
            with_time: false,
            with_zone: false,
            time: true,
            uuid: true,
            json: true,
            slashes: false,
        }
    }
}

impl Seen {
    fn add(&mut self, text: &str, kind: CellKind) {
        let text = text.trim();
        if kind == CellKind::Missing || text.is_empty() {
            self.nulls += 1;
            return;
        }
        self.values += 1;
        // `1` may be yes, but it is more often a number.
        self.boolean =
            self.boolean && boolean(text).is_some() && !matches!(text, "0" | "1" | "x" | "X");
        self.add_number(text, kind);
        if self.dates.contains(&true) {
            self.add_date(text);
        }
        self.time = self.time && is_time(text);
        self.uuid = self.uuid && text.len() == 36 && uuid::Uuid::parse_str(text).is_ok();
        self.json = self.json
            && text.starts_with(['{', '['])
            && (kind == CellKind::Exact || crate::data::json::check(text).is_ok());
    }

    fn add_number(&mut self, text: &str, kind: CellKind) {
        if self.numbers.iter().all(Option::is_none) {
            return;
        }
        // Codes, phone numbers, and words.
        let digits = text.strip_prefix('-').unwrap_or(text).as_bytes();
        let has_leading_zero = matches!(digits, [b'0', b'0'..=b'9', ..]);
        let is_code = digits.first() == Some(&b'+')
            || has_leading_zero
            || !digits.iter().any(u8::is_ascii_digit);
        if is_code {
            self.numbers = [None; NUMBERS.len()];
            return;
        }
        for ((decimal, thousands), slot) in NUMBERS.into_iter().zip(&mut self.numbers) {
            let Some(numbers) = slot else { continue };
            let options = match kind {
                // Always written the same way.
                CellKind::Exact => ValueOptions::default(),
                _ => ValueOptions {
                    decimal,
                    thousands,
                    ..ValueOptions::default()
                },
            };
            let Some(value) = number(text, &options) else {
                *slot = None;
                continue;
            };
            if value.contains(['e', 'E']) {
                numbers.has_exponent = true;
            } else if let Some((_, places)) = value.split_once('.') {
                numbers.has_fraction = true;
                if places.trim_end_matches('0').len() > 10 {
                    let is_same = |v: f64| v.to_string() == value.trim_end_matches('0');
                    match value.parse().is_ok_and(is_same) {
                        true => numbers.has_computed = true,
                        false => numbers.has_long = true,
                    }
                }
            } else {
                let size = value.strip_prefix('-').unwrap_or(&value).parse();
                numbers.largest = numbers.largest.max(size.unwrap_or(u64::MAX));
            }
        }
    }

    fn add_date(&mut self, text: &str) {
        for (order, fits) in DATES.into_iter().zip(&mut self.dates) {
            if !*fits {
                continue;
            }
            let Some((_, rest)) = date(text, order) else {
                *fits = false;
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let end = rest.find(['Z', '+', '-']).unwrap_or(rest.len());
            let (clock, zone) = rest.split_at(end);
            *fits = is_time(clock.trim());
            self.with_time = true;
            self.with_zone |= !zone.is_empty();
        }
        self.slashes |= text.contains('/');
    }

    fn kind(&self, values: &ValueOptions) -> ValueKind {
        // Nothing is known, and text takes anything.
        if self.values == 0 {
            return ValueKind::Text;
        }
        if self.boolean {
            return ValueKind::Boolean;
        }
        let format = (values.decimal, values.thousands);
        let numbers = NUMBERS.iter().position(|other| *other == format);
        if let Some(numbers) = numbers.and_then(|ix| self.numbers[ix]) {
            return match numbers {
                Numbers {
                    has_exponent: true, ..
                }
                | Numbers {
                    has_computed: true,
                    has_long: false,
                    ..
                } => ValueKind::Float,
                Numbers {
                    has_fraction: true, ..
                } => ValueKind::Decimal,
                Numbers { largest, .. } if largest <= i32::MAX as u64 => ValueKind::Integer,
                Numbers { largest, .. } if largest <= i64::MAX as u64 => ValueKind::BigInteger,
                _ => ValueKind::Decimal,
            };
        }
        let mut dates = DATES.iter().zip(self.dates);
        if dates.any(|(order, fits)| fits && *order == values.dates) {
            return match (self.with_time, self.with_zone) {
                (_, true) => ValueKind::DateTimeZone,
                (true, false) => ValueKind::DateTime,
                (false, false) => ValueKind::Date,
            };
        }
        match self {
            _ if self.time => ValueKind::Time,
            _ if self.uuid => ValueKind::Uuid,
            _ if self.json => ValueKind::Json,
            _ => ValueKind::Text,
        }
    }
}

fn is_time(text: &str) -> bool {
    let upper = text.to_ascii_uppercase();
    let clock = upper.trim_end_matches("AM").trim_end_matches("PM").trim();
    let parts: Vec<_> = clock.split(':').collect();
    let fits = |text: &str, max: u8| {
        let two = (1..=2).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
        two && text.parse::<u8>().is_ok_and(|value| value <= max)
    };
    match parts[..] {
        [hours, minutes] => fits(hours, 24) && fits(minutes, 59),
        [hours, minutes, seconds] => {
            let (seconds, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
            fits(hours, 24)
                && fits(minutes, 59)
                && fits(seconds, 60)
                && fraction.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

/// The way of writing that fits most columns.
fn choose(seen: &[Seen], prefers_comma: bool) -> ValueOptions {
    let with_values = || seen.iter().filter(|seen| seen.values > 0);
    let numbers = (0..NUMBERS.len()).max_by_key(|ix| {
        let columns = with_values().filter(|seen| seen.numbers[*ix].is_some());
        let liked = prefers_comma && NUMBERS[*ix].0 == ',';
        (columns.count(), liked, std::cmp::Reverse(*ix))
    });
    let (decimal, thousands) = NUMBERS[numbers.unwrap_or(0)];
    let columns = |ix: usize| with_values().filter(|seen| seen.dates[ix]).count();
    let slashes = with_values().any(|seen| seen.slashes && seen.dates.contains(&true));
    let dates = match columns(0).cmp(&columns(1)) {
        std::cmp::Ordering::Greater => DATES[0],
        std::cmp::Ordering::Less => DATES[1],
        std::cmp::Ordering::Equal if slashes => DATES[1],
        std::cmp::Ordering::Equal => DATES[0],
    };
    ValueOptions {
        decimal,
        thousands,
        dates,
        ..ValueOptions::default()
    }
}

/// A name for a new column that needs no quotes in most databases.
pub fn tidy_name(name: &str) -> String {
    let mut out = String::new();
    let mut previous = ' ';
    for c in name.trim().chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && previous.is_lowercase() {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        previous = c;
    }
    let out = out.trim_end_matches('_');
    match out.chars().next() {
        None => "column".into(),
        Some(first) if first.is_ascii_digit() => format!("_{out}"),
        Some(_) => out.chars().take(63).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guessed(rows: &[&[&str]]) -> (Vec<ValueKind>, ValueOptions) {
        let mut seen: Vec<Seen> = rows[0].iter().map(|_| Seen::default()).collect();
        for row in rows {
            for (seen, text) in seen.iter_mut().zip(*row) {
                seen.add(text, CellKind::Plain);
            }
        }
        let values = choose(&seen, false);
        (seen.iter().map(|seen| seen.kind(&values)).collect(), values)
    }

    #[test]
    fn types_from_values() {
        use ValueKind::*;
        fn kinds(rows: &[&[&str]]) -> Vec<ValueKind> {
            guessed(rows).0
        }
        let id = "0b0e3d1c-6a53-4c39-9d5e-2f1f6a1b2c3d";
        assert_eq!(
            kinds(&[
                &["1", "3000000000", "1.50", "2e5", "007", "yes", "", "x"],
                &["-2", "5", "12", "1", "123", "no", "", "1"],
            ]),
            [
                Integer, BigInteger, Decimal, Float, Text, Boolean, Text, Text
            ]
        );
        let times = [
            "2025-12-24",
            "2025-12-24 10:00",
            "2025-12-24T10:00:00.5Z",
            "10:15",
        ];
        assert_eq!(kinds(&[&times]), [Date, DateTime, DateTimeZone, Time]);
        assert_eq!(kinds(&[&[id, "{}", "NaN"]]), [Uuid, Json, Text]);
        assert_eq!(kinds(&[&["99999999999999999999"]]), [Decimal]);
        // MySQL would round it, but not amounts with that many digits.
        let computed = ["0.3333333333333333", "1.5"];
        assert_eq!(kinds(&[&computed[..1], &computed[1..]]), [Float]);
        assert_eq!(kinds(&[&["1.234567890123456789"]]), [Decimal]);
        assert_eq!(kinds(&[&["0"], &["1"]]), [Integer]);
        assert_eq!(kinds(&[&["+49 123"], &["1"]]), [Text]);
    }

    #[test]
    fn formats_from_values() {
        let (kinds, values) = guessed(&[
            &["1.234,50", "24.12.2025", "7"],
            &["0,99", "1.2.2025", "1.000"],
        ]);
        assert_eq!((values.decimal, values.thousands), (',', Some('.')));
        let german = [ValueKind::Decimal, ValueKind::Date, ValueKind::Integer];
        assert_eq!(kinds, german);
        let (kinds, values) = guessed(&[&["12/24/2025", "1,234"], &["1/2/2025", "5"]]);
        assert_eq!(values.dates, DateOrder::MonthDayYear);
        assert_eq!(values.thousands, Some(','));
        assert_eq!(kinds, [ValueKind::Date, ValueKind::Integer]);
        let (_, values) = guessed(&[&["1.5", "1.2.2025"]]);
        assert_eq!(
            (values.decimal, values.dates),
            ('.', DateOrder::DayMonthYear)
        );
    }

    #[test]
    fn tidy_names() {
        assert_eq!(tidy_name("First Name (old)"), "first_name_old");
        assert_eq!(tidy_name("orderId"), "order_id");
        assert_eq!(tidy_name("ID"), "id");
        assert_eq!(tidy_name("Größe"), "größe");
        assert_eq!(tidy_name("2nd"), "_2nd");
        assert_eq!(tidy_name("%"), "column");
    }
}
