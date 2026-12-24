//! The ways to make up a value.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use super::{
    pattern::Pattern,
    random::{Random, shuffled},
    words::{
        ADJECTIVES, COLORS, COMPANY, COMPANY_END, CURRENCIES, FIRST, JOBS, LAST, PLACES, PRODUCTS,
        STREETS, WORDS,
    },
};
use crate::catalog::ObjectName;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Generator {
    /// Nothing is written, so the server fills it in.
    Default,
    /// Always NULL.
    Null,
    /// The same in every row.
    Constant(String),
    Sequence {
        start: i64,
        step: i64,
    },
    Number {
        min: f64,
        max: f64,
        decimals: u8,
        #[serde(default)]
        spread: Spread,
    },
    /// The share of yes in percent.
    Boolean {
        yes: u8,
    },
    FirstName,
    LastName,
    FullName,
    /// Goes with the name in the same row, as does [`Generator::Username`].
    Email,
    Username,
    Phone,
    Street,
    City,
    Region,
    PostalCode,
    Country,
    CountryCode,
    Company,
    Job,
    Product,
    Color,
    Currency,
    Url,
    IpAddress,
    Uuid,
    Words {
        min: u16,
        max: u16,
    },
    Sentences {
        min: u16,
        max: u16,
    },
    /// Text that matches a regular expression.
    Pattern(String),
    OneOf(Vec<String>),
    /// Days as `2025-12-24`, both included.
    Date {
        from: jiff::civil::Date,
        to: jiff::civil::Date,
    },
    DateTime {
        from: jiff::civil::Date,
        to: jiff::civil::Date,
    },
    Time,
    /// A small object.
    Json,
    /// A value of a column in rows that exist.
    Reference {
        table: ObjectName,
        column: String,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Spread {
    #[default]
    Even,
    /// Most are near the middle.
    Middle,
    /// Most are small and few are large, such as prices.
    Low,
}

/// A generator that is ready to write.
pub enum Ready {
    Nothing,
    Plain(Generator),
    Pattern(Pattern),
    /// Of these.
    Pool(std::sync::Arc<Vec<Vec<String>>>, usize),
}

pub struct Spot<'a> {
    pub row: u64,
    pub seed: u64,
    /// For this value alone.
    pub random: Random,
    /// The same for all values of a row that belong together.
    pub person: Random,
    pub place: Random,
    /// For all columns of one foreign key.
    pub shared: Random,
    /// No value may come twice, if this generator can promise that.
    pub unique: bool,
    pub text: &'a mut String,
}

const DAY: u64 = 24 * 60 * 60;

/// In whole steps from the smallest: how many there are, if they can be
/// counted.
fn steps(min: f64, max: f64, decimals: u8) -> Option<(i128, u64)> {
    let scale = 10_f64.powi(decimals.into());
    let (low, high) = ((min * scale).ceil(), (max * scale).floor());
    let is_exact = low.abs() < 9e18 && high.abs() < 9e18 && low <= high;
    let count = (is_exact.then_some(high as i128 - low as i128)?) + 1;
    Some((low as i128, u64::try_from(count).ok()?))
}

fn decimal(value: i128, decimals: u8, out: &mut String) {
    let scale = 10_u128.pow(decimals.into());
    let size = value.unsigned_abs();
    if value < 0 {
        out.push('-');
    }
    let _ = write!(out, "{}", size / scale);
    if decimals > 0 {
        let width = usize::from(decimals);
        let _ = write!(out, ".{:0width$}", size % scale);
    }
}

fn plain(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            'a'..='z' | '0'..='9' => out.push(c),
            'ä' | 'á' | 'à' | 'ã' => out.push('a'),
            'ë' | 'é' | 'è' => out.push('e'),
            'í' | 'î' => out.push('i'),
            'ö' | 'ó' | 'ø' => out.push('o'),
            'ü' => out.push('u'),
            _ => {}
        }
    }
    out
}

fn digits(form: &str, random: &mut Random, out: &mut String) {
    for c in form.chars() {
        match c {
            '#' => out.push(char::from(b'0' + random.below(10) as u8)),
            '@' => out.push(char::from(b'A' + random.below(26) as u8)),
            c => out.push(c),
        }
    }
}

fn clock(random: &mut Random, out: &mut String) {
    let at = random.below(DAY);
    let _ = write!(out, "{:02}:{:02}:{:02}", at / 3600, at / 60 % 60, at % 60);
}

fn words(count: u64, random: &mut Random, out: &mut String) {
    for ix in 0..count {
        if ix > 0 {
            out.push(' ');
        }
        out.push_str(random.of(WORDS));
    }
}

fn between(min: u16, max: u16, random: &mut Random) -> u64 {
    let (min, max) = (min.min(max), min.max(max));
    u64::from(min) + random.below(u64::from(max - min) + 1)
}

impl Ready {
    /// How many different values there can be, for those that promise not to
    /// repeat one.
    pub fn distinct(&self) -> Option<u64> {
        match self {
            Self::Plain(Generator::Sequence { step, .. }) => (*step != 0).then_some(u64::MAX),
            Self::Plain(Generator::Number {
                min, max, decimals, ..
            }) => steps(*min, *max, *decimals).map(|(_, count)| count),
            Self::Plain(Generator::Uuid | Generator::Email | Generator::Username) => Some(u64::MAX),
            Self::Plain(Generator::OneOf(items)) => Some(items.len() as u64),
            Self::Pool(rows, _) => Some(rows.len() as u64),
            _ => None,
        }
    }

    /// Writes the value into `spot.text`. `false` means NULL.
    pub fn write(&self, spot: &mut Spot) -> bool {
        let generator = match self {
            Self::Nothing => return false,
            Self::Pattern(pattern) => {
                pattern.write(&mut spot.random, spot.text);
                return true;
            }
            Self::Pool(rows, column) => {
                let len = rows.len() as u64;
                let ix = match spot.unique {
                    true => shuffled(spot.row % len, len, spot.seed),
                    false => spot.shared.below(len),
                };
                spot.text.push_str(&rows[ix as usize][*column]);
                return true;
            }
            Self::Plain(generator) => generator,
        };
        let (random, out) = (&mut spot.random, &mut *spot.text);
        match generator {
            Generator::Default | Generator::Null | Generator::Reference { .. } => return false,
            Generator::Pattern(_) => return false,
            Generator::Constant(text) => out.push_str(text),
            Generator::Sequence { start, step } => {
                let at = i128::from(*start) + i128::from(*step) * i128::from(spot.row);
                let _ = write!(out, "{at}");
            }
            Generator::Number {
                min,
                max,
                decimals,
                spread,
            } => match steps(*min, *max, *decimals) {
                Some((low, count)) => {
                    let ix = match (spot.unique, spread) {
                        (true, _) => shuffled(spot.row % count, count, spot.seed),
                        (_, Spread::Even) => random.below(count),
                        (_, Spread::Middle) => {
                            // The sum of several is close to a bell curve.
                            let sum: f64 = (0..6).map(|_| random.share()).sum();
                            (sum / 6.0 * count as f64) as u64
                        }
                        (_, Spread::Low) => (random.share().powi(3) * count as f64) as u64,
                    };
                    decimal(low + i128::from(ix.min(count - 1)), *decimals, out);
                }
                None => {
                    let _ = write!(out, "{}", min + (max - min) * random.share());
                }
            },
            Generator::Boolean { yes } => {
                let is_yes = random.below(100) < u64::from(*yes);
                out.push_str(if is_yes { "true" } else { "false" });
            }
            Generator::FirstName => out.push_str(spot.person.of(FIRST)),
            Generator::LastName => {
                spot.person.next();
                out.push_str(spot.person.of(LAST));
            }
            Generator::FullName => {
                out.push_str(spot.person.of(FIRST));
                out.push(' ');
                out.push_str(spot.person.of(LAST));
            }
            Generator::Email | Generator::Username => {
                let first = plain(spot.person.of(FIRST));
                let last = plain(spot.person.of(LAST));
                let _ = write!(out, "{first}.{last}");
                match spot.unique {
                    true => {
                        let _ = write!(out, "{}", spot.row + 1);
                    }
                    false => {
                        let _ = write!(out, "{}", spot.person.below(100));
                    }
                }
                if *generator == Generator::Email {
                    // Reserved, so nobody ever gets such mail.
                    out.push('@');
                    out.push_str(random.of(&["example.com", "example.org", "example.net"]));
                }
            }
            Generator::Phone => {
                let form = random.of(&["+1 555 01##", "+44 20 7946 0###", "+49 30 23125 ###"]);
                digits(form, random, out);
            }
            Generator::Street => {
                let _ = write!(out, "{} {}", 1 + random.below(180), random.of(STREETS));
            }
            Generator::City => out.push_str(spot.place.of(PLACES).city),
            Generator::Region => out.push_str(spot.place.of(PLACES).region),
            Generator::Country => out.push_str(spot.place.of(PLACES).country),
            Generator::CountryCode => out.push_str(spot.place.of(PLACES).code),
            Generator::PostalCode => digits(spot.place.of(PLACES).postal, random, out),
            Generator::Company => {
                let _ = write!(out, "{} {}", random.of(COMPANY), random.of(COMPANY_END));
            }
            Generator::Job => out.push_str(random.of(JOBS)),
            Generator::Product => {
                let _ = write!(out, "{} {}", random.of(ADJECTIVES), random.of(PRODUCTS));
            }
            Generator::Color => out.push_str(random.of(COLORS)),
            Generator::Currency => out.push_str(random.of(CURRENCIES)),
            Generator::Url => {
                let _ = write!(out, "https://example.com/{}/", random.of(WORDS));
                let _ = write!(out, "{}-{}", random.of(WORDS), random.below(100_000));
            }
            Generator::IpAddress => {
                // From the blocks for documentation.
                out.push_str(random.of(&["192.0.2.", "198.51.100.", "203.0.113."]));
                let _ = write!(out, "{}", 1 + random.below(254));
            }
            Generator::Uuid => {
                let (high, low) = (random.next(), random.next());
                let bytes = (u128::from(high) << 64 | u128::from(low)).to_be_bytes();
                let id = uuid::Builder::from_random_bytes(bytes).into_uuid();
                let _ = write!(out, "{id}");
            }
            Generator::Words { min, max } => words(between(*min, *max, random), random, out),
            Generator::Sentences { min, max } => {
                for ix in 0..between(*min, *max, random) {
                    if ix > 0 {
                        out.push(' ');
                    }
                    let start = out.len();
                    words(4 + random.below(9), random, out);
                    if let Some(first) = out.get_mut(start..=start) {
                        first.make_ascii_uppercase();
                    }
                    out.push('.');
                }
            }
            Generator::OneOf(items) => {
                let len = items.len() as u64;
                if len == 0 {
                    return false;
                }
                let ix = match spot.unique {
                    true => shuffled(spot.row % len, len, spot.seed),
                    false => random.below(len),
                };
                out.push_str(&items[ix as usize]);
            }
            Generator::Date { from, to } | Generator::DateTime { from, to } => {
                let (from, to) = (*from.min(to), *from.max(to));
                let days = from.until(to).map_or(0, |span| span.get_days());
                let day = random.below(u64::from(days.unsigned_abs()) + 1);
                let day = from.saturating_add(jiff::Span::new().days(day as i64));
                let _ = write!(out, "{day}");
                if matches!(generator, Generator::DateTime { .. }) {
                    out.push(' ');
                    clock(random, out);
                }
            }
            Generator::Time => clock(random, out),
            Generator::Json => {
                let (key, tag) = (random.of(WORDS), random.of(WORDS));
                let _ = write!(
                    out,
                    r#"{{"{key}": {}, "tag": "{tag}", "active": {}}}"#,
                    random.below(1000),
                    random.below(2) == 1
                );
            }
        }
        true
    }
}
