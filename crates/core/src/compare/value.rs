//! What a value means, whatever server it is from, and whether another column
//! can hold it.
//!
//! Servers write the same value in different ways: `1.0` and `1.00`, `t` and
//! `1`, JSON with its keys in another order. [`Meaning::same`] sees through
//! that. When in doubt, two values are different: a difference that isn't one
//! can be looked at, one that nobody hears about can't.

use std::{borrow::Cow, cmp::Ordering, fmt::Write as _};

use serde_json::value::RawValue;

use super::loose;
use crate::{
    Cell, Storage, Stored,
    data::{Decimal, instant},
    sqlite::value::Affinity,
};

/// What a column can hold.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Boolean,
    Whole {
        min: i128,
        max: i128,
    },
    Decimal {
        /// Digits before the point, and behind it. `None` for any number.
        size: Option<(u32, u32)>,
        /// Also takes `NaN` and `Infinity`.
        specials: bool,
    },
    Float {
        single: bool,
        specials: bool,
    },
    Text {
        /// In characters.
        chars: Option<u64>,
        bytes: Option<u64>,
        /// Spaces at the end are no part of the value.
        padded: bool,
        /// Takes the character 0.
        nul: bool,
    },
    Bytes {
        max: Option<u64>,
        /// Shorter values are filled up with zeros.
        fixed: bool,
        /// What stands in front of the digits.
        prefix: &'static str,
    },
    Bits {
        length: Option<u64>,
        varying: bool,
        /// It is a number, so that zeros in front don't count.
        number: bool,
    },
    Date {
        /// From year 1 to 9999, but also dates such as `0000-00-00`.
        lax: bool,
    },
    Time {
        places: u32,
        /// Up to 838 hours, and negative.
        long: bool,
    },
    Moment {
        zone: bool,
        places: u32,
        lax: bool,
    },
    Json {
        /// Keeps any number as it is.
        exact: bool,
    },
    Uuid,
    /// Only one kind of server knows it.
    Own {
        driver: &'static str,
        name: String,
    },
    /// Takes values of any kind, whatever its type says.
    Loose {
        affinity: Affinity,
        /// What the type is meant for, if there is one.
        meant: Option<Box<Shape>>,
    },
}

/// A value with its kind, if the column doesn't say that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Value<'a> {
    pub text: Cow<'a, str>,
    pub storage: Option<Storage>,
}

impl<'a> Value<'a> {
    pub fn new(text: impl Into<Cow<'a, str>>, storage: Option<Storage>) -> Self {
        Self {
            text: text.into(),
            storage,
        }
    }

    /// `None` for NULL.
    pub fn of(cell: Cell<'a>) -> Option<Self> {
        Some(Self::new(cell.text?, cell.storage))
    }

    pub fn into_stored(self) -> Stored {
        Stored {
            text: self.text.into_owned(),
            storage: self.storage,
        }
    }

    pub fn cell(&self) -> Cell<'_> {
        Cell {
            text: Some(&self.text),
            storage: self.storage,
        }
    }
}

impl<'a> From<&'a str> for Value<'a> {
    fn from(text: &'a str) -> Self {
        Self::new(text, None)
    }
}

impl<'a> From<&'a Value<'_>> for Value<'a> {
    fn from(value: &'a Value<'_>) -> Self {
        Self::new(&*value.text, value.storage)
    }
}

impl From<String> for Value<'_> {
    fn from(text: String) -> Self {
        Self::new(text, None)
    }
}

impl<'a> From<&'a Stored> for Value<'a> {
    fn from(value: &'a Stored) -> Self {
        Self::new(value.text.as_str(), value.storage)
    }
}

/// How two columns are compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Meaning {
    Number,
    Float {
        single: bool,
    },
    Text {
        padded: bool,
    },
    Bytes,
    Bits {
        number: bool,
    },
    Time,
    Moment,
    Json,
    Uuid,
    /// As it is written.
    Raw,
    /// As a column would store it, down to its kind.
    Stored {
        affinity: Affinity,
    },
}

impl Shape {
    /// How a column like this is compared with another one, if it can be.
    pub fn meaning(&self, other: &Self) -> Option<Meaning> {
        use Shape::*;
        let is_number = |shape: &Self| matches!(shape, Boolean | Whole { .. } | Decimal { .. });
        Some(match (self, other) {
            // What the first one makes of it, as that is where it would go.
            (Loose { affinity, .. }, Loose { .. }) => Meaning::Stored {
                affinity: *affinity,
            },
            (Loose { meant, .. }, other) | (other, Loose { meant, .. }) => {
                loose::meaning(meant.as_deref(), other)?
            }
            (Float { single: a, .. }, Float { single: b, .. }) => {
                Meaning::Float { single: *a || *b }
            }
            (Float { single, .. }, number) | (number, Float { single, .. })
                if is_number(number) =>
            {
                Meaning::Float { single: *single }
            }
            (a, b) if is_number(a) && is_number(b) => Meaning::Number,
            (Text { padded: a, .. }, Text { padded: b, .. }) => Meaning::Text { padded: *a || *b },
            (Bytes { .. }, Bytes { .. }) => Meaning::Bytes,
            (Bits { number: a, .. }, Bits { number: b, .. }) => Meaning::Bits { number: *a || *b },
            (Time { .. }, Time { .. }) => Meaning::Time,
            (Date { .. } | Moment { .. }, Date { .. } | Moment { .. }) => Meaning::Moment,
            (Json { .. }, Json { .. } | Text { .. }) | (Text { .. }, Json { .. }) => Meaning::Json,
            (Uuid, Uuid | Text { .. }) | (Text { .. }, Uuid) => Meaning::Uuid,
            (Own { driver: a, name: b }, Own { driver: c, name: d }) if a == c && b == d => {
                Meaning::Raw
            }
            // A float of four bytes shows more digits on some servers.
            (Text { .. }, Float { single, .. }) | (Float { single, .. }, Text { .. }) => {
                Meaning::Float { single: *single }
            }
            (Text { .. }, _) | (_, Text { .. }) => Meaning::Raw,
            _ => return None,
        })
    }

    /// What a column is for, even if it takes anything else, too.
    pub fn meant(&self) -> &Self {
        const TEXT: Shape = Shape::Text {
            chars: None,
            bytes: None,
            padded: false,
            nul: true,
        };
        match self {
            Self::Loose { meant, .. } => meant.as_deref().unwrap_or(&TEXT),
            shape => shape,
        }
    }

    /// Whether rows can be put in the same order by it on every server.
    pub fn has_order(&self) -> bool {
        !matches!(self, Self::Json { .. })
    }
}

impl Meaning {
    pub fn same<'a, 'b>(self, a: impl Into<Value<'a>>, b: impl Into<Value<'b>>) -> bool {
        let (a, b) = (a.into(), b.into());
        a == b || self.canonical(a) == self.canonical(b)
    }

    /// The one way to write this value. What makes no sense stays as it is.
    pub fn canonical<'a>(self, value: impl Into<Value<'a>>) -> Value<'a> {
        let value = value.into();
        match (value.storage, value.text) {
            (Some(storage), text) => {
                loose::canonical(self, Value::new(text, value.storage), storage)
            }
            (None, Cow::Borrowed(text)) => Value::new(self.canonical_text(text), None),
            (None, Cow::Owned(text)) => self.canonical_text(&text).into_owned().into(),
        }
    }

    pub(super) fn canonical_text(self, text: &str) -> Cow<'_, str> {
        match self {
            Self::Number => number(text),
            Self::Float { single } => match float(text, single) {
                Some(number) => Cow::Owned(number.to_string()),
                None => Cow::Borrowed(text),
            },
            Self::Text { padded: true } => Cow::Borrowed(text.trim_end_matches(' ')),
            Self::Text { padded: false } | Self::Raw | Self::Stored { .. } => Cow::Borrowed(text),
            Self::Bytes => Cow::Owned(digits_of(text).to_ascii_lowercase()),
            Self::Bits { number: true } => match text.trim_start_matches('0') {
                "" => Cow::Borrowed("0"),
                bits => Cow::Borrowed(bits),
            },
            Self::Bits { number: false } => Cow::Borrowed(text),
            Self::Time => Cow::Borrowed(without_zeros(text)),
            Self::Moment => moment(text),
            Self::Json => match json(text) {
                Some(text) => Cow::Owned(text),
                None => Cow::Borrowed(text),
            },
            Self::Uuid => uuid(text),
        }
    }

    /// Which of two canonical values comes first. `None` if that can't be said.
    pub fn order<'a, 'b>(
        self,
        a: impl Into<Value<'a>>,
        b: impl Into<Value<'b>>,
    ) -> Option<Ordering> {
        let (a, b) = (a.into(), b.into());
        if a.storage.is_some() || b.storage.is_some() {
            return match a == b {
                true => Some(Ordering::Equal),
                false => loose::order(self, &a, &b),
            };
        }
        let (a, b) = (&*a.text, &*b.text);
        Some(match self {
            _ if a == b => Ordering::Equal,
            Self::Number => order_numbers(a, b),
            Self::Float { .. } => {
                let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
                // `NaN` comes last whatever its sign.
                match (a.is_nan(), b.is_nan()) {
                    (false, false) => a.partial_cmp(&b)?,
                    (a, b) => a.cmp(&b),
                }
            }
            Self::Time | Self::Moment => instant(a)?.cmp(&instant(b)?),
            Self::Bits { number: true } => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
            _ => a.as_bytes().cmp(b.as_bytes()),
        })
    }
}

pub(super) fn number(text: &str) -> Cow<'_, str> {
    match text {
        "t" | "true" => return Cow::Borrowed("1"),
        "f" | "false" => return Cow::Borrowed("0"),
        _ => {}
    }
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let is_plain = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !is_plain(whole)
        || !is_plain(fraction)
        || digits.len() < 1 + usize::from(digits.contains('.'))
    {
        return match text.parse::<Decimal>() {
            Ok(number) => Cow::Owned(number.trimmed().to_string()),
            Err(_) => Cow::Borrowed(text),
        };
    }
    let is_short = !(whole.len() > 1 && whole.starts_with('0'))
        && !whole.is_empty()
        && !digits.contains('.')
        && !(sign == "-" && whole == "0");
    if is_short {
        return Cow::Borrowed(text);
    }
    let whole = whole.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    let fraction = fraction.trim_end_matches('0');
    Cow::Owned(match fraction {
        "" if whole == "0" => "0".to_owned(),
        "" => format!("{sign}{whole}"),
        _ => format!("{sign}{whole}.{fraction}"),
    })
}

/// Both canonical.
fn order_numbers(a: &str, b: &str) -> Ordering {
    let rank = |text: &str| match text {
        "-Infinity" => 0,
        "Infinity" => 2,
        "NaN" => 3,
        _ => 1,
    };
    if rank(a) != 1 || rank(b) != 1 {
        return rank(a).cmp(&rank(b));
    }
    let magnitude = |a: &str, b: &str| {
        let (a, a_rest) = a.split_once('.').unwrap_or((a, ""));
        let (b, b_rest) = b.split_once('.').unwrap_or((b, ""));
        let whole = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
        whole.then_with(|| a_rest.cmp(b_rest))
    };
    match (a.strip_prefix('-'), b.strip_prefix('-')) {
        (Some(a), Some(b)) => magnitude(b, a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => magnitude(a, b),
    }
}

/// `-0` is 0.
pub(super) fn float(text: &str, single: bool) -> Option<f64> {
    let number: f64 = match text {
        "t" | "true" => 1.0,
        "f" | "false" => 0.0,
        _ => text.parse().ok()?,
    };
    let number = match single {
        true => f64::from(text.parse::<f32>().unwrap_or(number as f32)),
        false => number,
    };
    Some(if number == 0.0 { 0.0 } else { number })
}

/// The digits of bytes, without what says that these are some.
fn digits_of(text: &str) -> &str {
    let digits = text.strip_prefix("\\x").or_else(|| text.strip_prefix("0x"));
    digits.unwrap_or(text)
}

/// Without zeros at the end of the fraction of a second.
fn without_zeros(text: &str) -> &str {
    match text.rfind('.') {
        Some(_) => text.trim_end_matches('0').trim_end_matches('.'),
        None => text,
    }
}

/// A day is its first moment. Those with a zone are in UTC already, as every
/// session is told to write them so.
fn moment(text: &str) -> Cow<'_, str> {
    let (text, end) = match text.strip_suffix(" BC") {
        Some(text) => (text, " BC"),
        None => (text, ""),
    };
    let text = text.strip_suffix("+00").unwrap_or(text);
    if !text.contains('-') || text.ends_with("infinity") {
        return Cow::Borrowed(text);
    }
    let text = without_zeros(text);
    match (text.contains(':'), end) {
        (true, "") => Cow::Borrowed(text),
        (true, _) => Cow::Owned(format!("{text}{end}")),
        (false, _) => Cow::Owned(format!("{text} 00:00:00{end}")),
    }
}

fn uuid(text: &str) -> Cow<'_, str> {
    let digits: String = text
        .chars()
        .filter(|c| !matches!(c, '-' | '{' | '}'))
        .collect();
    let is_one = digits.len() == 32 && digits.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !is_one {
        return Cow::Borrowed(text);
    }
    let digits = digits.to_ascii_lowercase();
    let parts = [0..8, 8..12, 12..16, 16..20, 20..32].map(|part| &digits[part]);
    let written = parts.join("-");
    match written == text {
        true => Cow::Borrowed(text),
        false => Cow::Owned(written),
    }
}

/// Objects with sorted keys and numbers without needless zeros.
fn json(text: &str) -> Option<String> {
    let value: &RawValue = serde_json::from_str(text).ok()?;
    let mut out = String::with_capacity(text.len());
    write_json(value, &mut out)?;
    Some(out)
}

/// The members of an object as they stand there, also those that come twice.
struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de> serde::Deserialize<'de> for Members<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(source: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Members<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        source.deserialize_map(Visitor)
    }
}

fn write_json(value: &RawValue, out: &mut String) -> Option<()> {
    let text = value.get();
    match text.as_bytes().first()? {
        b'{' => {
            let Members(mut members) = serde_json::from_str(text).ok()?;
            members.sort_by(|a, b| a.0.cmp(&b.0));
            out.push('{');
            for (name, value) in members {
                write!(out, "{}:", serde_json::to_string(&name).ok()?).ok()?;
                write_json(value, out)?;
                out.push(',');
            }
            out.push('}');
        }
        b'[' => {
            let items: Vec<&RawValue> = serde_json::from_str(text).ok()?;
            out.push('[');
            for item in items {
                write_json(item, out)?;
                out.push(',');
            }
            out.push(']');
        }
        b'"' => {
            let text: String = serde_json::from_str(text).ok()?;
            out.push_str(&serde_json::to_string(&text).ok()?);
        }
        b't' | b'f' | b'n' => out.push_str(text),
        _ => out.push_str(&number(text)),
    }
    Some(())
}

/// Whether a server that keeps numbers in JSON as `bigint` or `double` would
/// change one.
fn json_loses(text: &str) -> Option<bool> {
    fn loses(value: &RawValue) -> Option<bool> {
        let text = value.get();
        Some(match text.as_bytes().first()? {
            b'{' => {
                let Members(members) = serde_json::from_str(text).ok()?;
                let mut lost = members.iter().map(|(_, value)| loses(value));
                lost.any(|lost| lost.unwrap_or(true))
            }
            b'[' => {
                let items: Vec<&RawValue> = serde_json::from_str(text).ok()?;
                items.into_iter().any(|item| loses(item).unwrap_or(true))
            }
            b'"' | b't' | b'f' | b'n' => false,
            _ => {
                let exact = number(text);
                let is_whole = exact.parse::<i64>().is_ok() || exact.parse::<u64>().is_ok();
                let is_plain = is_whole && !text.contains(['.', 'e', 'E']);
                !is_plain && !keeps(&exact, false)
            }
        })
    }
    loses(serde_json::from_str(text).ok()?)
}

/// Whether a float shows the same digits again.
pub(super) fn keeps(exact: &str, single: bool) -> bool {
    let shown = match single {
        true => exact.parse::<f32>().map(|number| number.to_string()),
        false => exact.parse::<f64>().map(|number| number.to_string()),
    };
    shown.is_ok_and(|shown| number(&shown) == *exact)
}

/// The value as a column of the shape `to` reads it, without losing anything.
/// The error says why there is no way, and goes on after the value.
pub fn fit<'a>(value: impl Into<Value<'a>>, from: &Shape, to: &Shape) -> Result<Value<'a>, String> {
    let value = value.into();
    match (from, to) {
        (_, Shape::Loose { affinity, .. }) => loose::fit_into(value, from, *affinity),
        (Shape::Loose { .. }, _) => loose::fit_out_of(value, to),
        _ => match value.text {
            Cow::Borrowed(text) => Ok(Value::new(fit_plain(text, from, to)?, None)),
            Cow::Owned(text) => Ok(fit_plain(&text, from, to)?.into_owned().into()),
        },
    }
}

/// The same where the columns say what a value is.
pub(super) fn fit_plain<'a>(
    text: &'a str,
    from: &Shape,
    to: &Shape,
) -> Result<Cow<'a, str>, String> {
    let too_long = |max: u64, what: &str| Err(format!("is longer than {max} {what}"));
    let no_such = || Err("can't be written in this type".to_owned());
    match to {
        Shape::Boolean => match &*number(text) {
            "1" => Ok("true".into()),
            "0" => Ok("false".into()),
            _ => Err("is neither true nor false".into()),
        },
        Shape::Whole { min, max } => {
            let value = number(text);
            if value.contains('.') {
                return Err("isn't a whole number".into());
            }
            match value.parse::<i128>() {
                Ok(value) if (*min..=*max).contains(&value) => Ok(Cow::Owned(value.to_string())),
                Ok(_) => Err(format!("isn't between {min} and {max}")),
                Err(_) => Err("isn't a whole number".into()),
            }
        }
        Shape::Decimal { size, specials } => {
            let value = match from {
                // Its own digits, not all those of the binary number.
                Shape::Float { single: true, .. } => match text.parse::<f32>() {
                    Ok(value) if value.is_finite() => Cow::Owned(value.to_string()),
                    _ => Cow::Borrowed(text),
                },
                _ => number(text),
            };
            if matches!(&*value, "NaN" | "Infinity" | "-Infinity") {
                return match specials {
                    true => Ok(Cow::Borrowed(text)),
                    false => Err("isn't a number that this type knows".into()),
                };
            }
            let digits = number(&value).into_owned();
            let (whole, fraction) = digits.split_once('.').unwrap_or((&digits, ""));
            let whole = whole.trim_start_matches('-').trim_start_matches('0');
            match size {
                Some((_, places)) if fraction.len() > *places as usize => {
                    Err(format!("has more than {places} digits after the point"))
                }
                Some((before, _)) if whole.len() > *before as usize => {
                    Err(format!("has more than {before} digits before the point"))
                }
                // As it was written, with all its zeros.
                None if !matches!(from, Shape::Float { .. } | Shape::Boolean) => {
                    Ok(Cow::Borrowed(text))
                }
                _ => Ok(Cow::Owned(digits)),
            }
        }
        Shape::Float { single, specials } => {
            let value = match from {
                Shape::Float { single: true, .. } => float(text, true),
                _ => float(text, false),
            };
            let Some(value) = value else {
                return Err("isn't a number".into());
            };
            if !value.is_finite() {
                return match specials {
                    true => Ok(Cow::Borrowed(text)),
                    false => Err("isn't a number that this type knows".into()),
                };
            }
            let is_kept = match from {
                Shape::Float { single: true, .. } => true,
                Shape::Float { .. } => !single || f64::from(value as f32) == value,
                _ => keeps(&number(text), *single),
            };
            // It counts as 0, but is a value of its own.
            if value == 0.0 && text.starts_with('-') && matches!(from, Shape::Float { .. }) {
                return Ok(Cow::Borrowed("-0"));
            }
            match is_kept {
                // With all digits, as the shortest text of the largest number is
                // too large for some servers.
                true if *single => Ok(Cow::Owned(f64::from(value as f32).to_string())),
                true => Ok(Cow::Owned(value.to_string())),
                false => Err("has more digits than this type keeps".into()),
            }
        }
        Shape::Text {
            chars,
            bytes,
            padded,
            nul,
        } => {
            let text: Cow<str> = match from {
                Shape::Text { padded: true, .. } => text.trim_end_matches(' ').into(),
                Shape::Boolean => if number(text) == "1" { "true" } else { "false" }.into(),
                Shape::Float { single: true, .. } => match text.parse::<f32>() {
                    Ok(value) if value.is_finite() => value.to_string().into(),
                    _ => text.into(),
                },
                _ => text.into(),
            };
            if *padded && text.ends_with(' ') {
                return Err("ends with spaces, which this type doesn't keep".into());
            }
            if !nul && text.contains('\0') {
                return Err("contains the character 0, which this database can't store".into());
            }
            if let Some(max) = chars
                && text.len() as u64 > *max
                && text.chars().count() as u64 > *max
            {
                return too_long(*max, "characters");
            }
            if let Some(max) = bytes
                && text.len() as u64 > *max
            {
                return too_long(*max, "bytes");
            }
            Ok(text)
        }
        Shape::Bytes { max, fixed, prefix } => {
            if !matches!(from, Shape::Bytes { .. }) {
                return no_such();
            }
            let digits = digits_of(text);
            let length = digits.len() as u64 / 2;
            match max {
                Some(max) if length > *max => too_long(*max, "bytes"),
                Some(max) if *fixed && length < *max => Err(format!(
                    "is shorter than {max} bytes, and would be filled up"
                )),
                _ => Ok(Cow::Owned(format!("{prefix}{digits}"))),
            }
        }
        Shape::Bits {
            length,
            varying,
            number,
        } => {
            let was = match from {
                Shape::Bits { number, .. } => number,
                Shape::Text { .. } if text.bytes().all(|byte| matches!(byte, b'0' | b'1')) => {
                    &false
                }
                _ => return no_such(),
            };
            let short = match *number || *was {
                true => text.trim_start_matches('0'),
                false => text,
            };
            match length {
                Some(length) if short.len() as u64 > *length => too_long(*length, "bits"),
                Some(length) if !varying && (*number || *was) => {
                    Ok(Cow::Owned(format!("{short:0>0$}", *length as usize)))
                }
                Some(length) if !varying && (text.len() as u64) < *length => Err(format!(
                    "is shorter than {length} bits, and would be filled up"
                )),
                _ => Ok(Cow::Borrowed(text)),
            }
        }
        Shape::Date { lax } => {
            let value = moment(text);
            if value.ends_with("infinity") {
                return match lax {
                    true => Err("isn't a day that this type knows".into()),
                    false => Ok(Cow::Borrowed(text)),
                };
            }
            check_day(&value, *lax)?;
            match value.split_once(" 00:00:00") {
                Some((day, end)) => Ok(Cow::Owned(format!("{day}{end}"))),
                None => Err("has a time, which this type can't hold".into()),
            }
        }
        Shape::Time { places, long } => {
            let value = without_zeros(text);
            check_places(value, *places)?;
            let hours = value.split(':').next().unwrap_or_default();
            let is_day = hours.parse::<u32>().is_ok_and(|hours| hours < 24) || value == "24:00:00";
            match is_day || *long {
                true => Ok(Cow::Borrowed(value)),
                false => Err("isn't a time of day".into()),
            }
        }
        Shape::Moment { zone, places, lax } => {
            let value = moment(text);
            if value.ends_with("infinity") {
                return match lax {
                    true => Err("isn't a time that this type knows".into()),
                    false => Ok(Cow::Borrowed(text)),
                };
            }
            check_day(&value, *lax)?;
            check_places(value.trim_end_matches(" BC"), *places)?;
            // Servers that are strict about days also know offsets.
            match value.strip_suffix(" BC") {
                Some(value) if *zone => Ok(Cow::Owned(format!("{value}+00 BC"))),
                None if *zone && !lax => Ok(Cow::Owned(format!("{value}+00"))),
                _ => Ok(Cow::Owned(value.into_owned())),
            }
        }
        Shape::Json { exact } => match json_loses(text) {
            None => Err("isn't valid JSON".into()),
            Some(true) if !exact => {
                Err("has a number with more digits than this database keeps in JSON".into())
            }
            Some(_) => Ok(Cow::Borrowed(text)),
        },
        Shape::Uuid => {
            let value = uuid(text);
            match value.len() == 36 && value.matches('-').count() == 4 {
                true => Ok(value),
                false => Err("isn't a UUID".into()),
            }
        }
        Shape::Loose { .. } => no_such(),
        Shape::Own { .. } => match from == to || matches!(from, Shape::Text { .. }) {
            true => Ok(Cow::Borrowed(text)),
            false => no_such(),
        },
    }
}

/// `lax` servers know no year before 1 or after 9999, but days that aren't
/// any. Others are the other way round.
fn check_day(value: &str, lax: bool) -> Result<(), String> {
    let mut parts = value.split(['-', ' ']);
    let mut next = || parts.next().and_then(|part| part.parse::<u32>().ok());
    let (Some(year), Some(month), Some(day)) = (next(), next(), next()) else {
        return Err("isn't a date".into());
    };
    if lax {
        return match year <= 9999 && !value.ends_with(" BC") {
            true => Ok(()),
            false => Err("is outside of the years this type knows".into()),
        };
    }
    let leap = i16::try_from(year % 400 + 400).unwrap_or(400);
    let day = jiff::civil::Date::new(leap, month as i8, day as i8);
    match day.is_ok() && (year > 0) {
        true => Ok(()),
        false => Err("isn't a day that exists".into()),
    }
}

fn check_places(value: &str, places: u32) -> Result<(), String> {
    let fraction = value.rsplit_once('.').map_or("", |(_, fraction)| fraction);
    match fraction.len() > places as usize {
        true if places == 0 => Err("has fractions of a second, which this type can't hold".into()),
        true => Err(format!("has more than {places} digits after the second")),
        false => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: Shape = Shape::Text {
        chars: None,
        bytes: None,
        padded: false,
        nul: false,
    };
    const ANY: Shape = Shape::Decimal {
        size: None,
        specials: true,
    };

    #[test]
    fn values_are_the_same_if_they_mean_the_same() {
        let moment = Meaning::Moment;
        for (meaning, a, b, same) in [
            (Meaning::Number, "1.0", "1.00", true),
            (Meaning::Number, "-0.00", "0", true),
            (Meaning::Number, "007", "7", true),
            (Meaning::Number, "1e2", "100", true),
            (Meaning::Number, "t", "1", true),
            (
                Meaning::Number,
                "12345678901234567890.1",
                "12345678901234567890.2",
                false,
            ),
            (Meaning::Number, "", "0", false),
            (Meaning::Number, ".", "0", false),
            (Meaning::Number, "-", "0", false),
            (Meaning::Number, "NaN", "0", false),
            (
                Meaning::Float { single: true },
                "0.1",
                "0.10000000149011612",
                true,
            ),
            (
                Meaning::Float { single: false },
                "0.1",
                "0.10000000149011612",
                false,
            ),
            (Meaning::Float { single: false }, "1e300", "1E+300", true),
            (Meaning::Text { padded: false }, "a", "a ", false),
            (Meaning::Text { padded: true }, "a", "a  ", true),
            (Meaning::Text { padded: true }, "a", "a\t", false),
            (Meaning::Text { padded: false }, "a", "A", false),
            (Meaning::Bytes, "\\x00ff", "0x00FF", true),
            (Meaning::Bytes, "\\x00ff", "0xFF", false),
            (Meaning::Bits { number: true }, "0101", "101", true),
            (Meaning::Bits { number: false }, "0101", "101", false),
            (Meaning::Time, "10:00:00", "10:00:00.000", true),
            (
                moment,
                "2020-01-01 10:00:00+00",
                "2020-01-01 10:00:00.000000",
                true,
            ),
            (moment, "2020-01-01", "2020-01-01 00:00:00", true),
            (moment, "2020-01-10", "2020-01-1", false),
            (moment, "0044-03-15 BC", "0044-03-15", false),
            (moment, "0044-03-15 BC", "0044-03-15 00:00:00 BC", true),
            (moment, "infinity", "-infinity", false),
            (
                Meaning::Json,
                r#"{"a": 1.0, "b": [1e1]}"#,
                r#"{"b":[10],"a":1}"#,
                true,
            ),
            (Meaning::Json, r#"["é"]"#, r#"["\u00e9"]"#, true),
            (Meaning::Json, r#"{"a": 1, "a": 2}"#, r#"{"a": 2}"#, false),
            (Meaning::Json, r#"{"a": null}"#, "{}", false),
            (Meaning::Json, r#""1""#, "1", false),
            (Meaning::Json, "[[1],2]", "[[1,2]]", false),
            (
                Meaning::Uuid,
                "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11",
                "a0eebc999c0b4ef8bb6d6bb9bd380a11",
                true,
            ),
        ] {
            assert_eq!(meaning.same(a, b), same, "{meaning:?}: {a} and {b}");
        }
    }

    #[test]
    fn canonical_values_have_one_order() {
        let ordered = |meaning: Meaning, values: &[&str]| {
            let values: Vec<_> = values
                .iter()
                .map(|value| meaning.canonical_text(value))
                .collect();
            for (at, a) in values.iter().enumerate() {
                for (other, b) in values.iter().enumerate() {
                    assert_eq!(
                        meaning.order(&**a, &**b),
                        Some(at.cmp(&other)),
                        "{a} and {b}"
                    );
                }
            }
        };
        ordered(
            Meaning::Number,
            &[
                "-Infinity",
                "-100",
                "-20.5",
                "-20.45",
                "-9",
                "-0.5",
                "0",
                "0.045",
                "0.5",
                "9.99",
                "10",
                "18446744073709551615",
                "Infinity",
                "NaN",
            ],
        );
        ordered(
            Meaning::Float { single: false },
            &[
                "-inf", "-1e300", "-1", "-1e-300", "0", "2", "10", "1e300", "inf", "NaN",
            ],
        );
        ordered(
            Meaning::Text { padded: false },
            &["", "B", "a", "a ", "aa", "ä", "🦦"],
        );
        ordered(Meaning::Bytes, &["0x", "\\x00", "0x00FF", "\\x01", "0xFF"]);
        ordered(
            Meaning::Moment,
            &[
                "-infinity",
                "0044-03-15 BC",
                "0001-01-01",
                "2020-01-01",
                "2020-01-01 00:00:00.5",
                "10000-01-01 00:00:00",
                "infinity",
            ],
        );
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let whole = Shape::Whole {
            min: -128,
            max: 127,
        };
        let decimal = Shape::Decimal {
            size: Some((3, 2)),
            specials: false,
        };
        let double = Shape::Float {
            single: false,
            specials: false,
        };
        let single = Shape::Float {
            single: true,
            specials: false,
        };
        let short = |chars, padded| Shape::Text {
            chars: Some(chars),
            bytes: None,
            padded,
            nul: true,
        };
        let bytes = |max, fixed| Shape::Bytes {
            max: Some(max),
            fixed,
            prefix: "0x",
        };
        let moment = |zone, places, lax| Shape::Moment { zone, places, lax };
        let day = |lax| Shape::Date { lax };
        let bits = |length, varying, number| Shape::Bits {
            length: Some(length),
            varying,
            number,
        };
        let json = |exact| Shape::Json { exact };
        let clock = |places, long| Shape::Time { places, long };
        for (text, from, to, wanted) in [
            ("127", &ANY, &whole, Ok("127")),
            ("5.00", &ANY, &whole, Ok("5")),
            ("128", &ANY, &whole, Err("isn't between")),
            ("1.5", &ANY, &whole, Err("isn't a whole")),
            ("t", &Shape::Boolean, &whole, Ok("1")),
            ("2", &whole, &Shape::Boolean, Err("neither")),
            ("123.45", &ANY, &decimal, Ok("123.45")),
            ("123.450", &ANY, &decimal, Ok("123.45")),
            ("0.455", &ANY, &decimal, Err("after the point")),
            ("1234", &ANY, &decimal, Err("before the point")),
            ("NaN", &ANY, &decimal, Err("knows")),
            ("NaN", &ANY, &ANY, Ok("NaN")),
            ("1.500", &ANY, &ANY, Ok("1.500")),
            ("0.10000000149011612", &single, &ANY, Ok("0.1")),
            ("0.1", &ANY, &double, Ok("0.1")),
            ("0.1234567890123456789", &ANY, &double, Err("more digits")),
            ("0.1", &double, &single, Err("more digits")),
            ("0.5", &double, &single, Ok("0.5")),
            ("a\0", &TEXT, &TEXT, Err("character 0")),
            ("äöü", &TEXT, &short(3, false), Ok("äöü")),
            ("äöüx", &TEXT, &short(3, false), Err("longer than 3")),
            ("a ", &TEXT, &short(3, true), Err("spaces")),
            ("a  ", &short(3, true), &short(1, true), Ok("a")),
            ("t", &Shape::Boolean, &TEXT, Ok("true")),
            ("\\x00FF", &bytes(9, false), &bytes(2, true), Ok("0x00FF")),
            ("\\x00", &bytes(9, false), &bytes(2, true), Err("shorter")),
            (
                "\\x000000",
                &bytes(9, false),
                &bytes(2, false),
                Err("longer"),
            ),
            (
                "0101",
                &bits(4, false, false),
                &bits(10, false, true),
                Ok("0000000101"),
            ),
            (
                "01",
                &bits(2, false, false),
                &bits(4, false, false),
                Err("shorter"),
            ),
            ("0000-00-00", &day(true), &day(false), Err("exists")),
            ("2023-02-29", &day(true), &day(false), Err("exists")),
            ("2024-02-29", &day(true), &day(false), Ok("2024-02-29")),
            ("0000-00-00", &day(true), &day(true), Ok("0000-00-00")),
            ("0044-03-15 BC", &day(false), &day(true), Err("years")),
            ("infinity", &day(false), &day(true), Err("knows")),
            (
                "2020-01-01 10:00:00",
                &moment(false, 6, false),
                &day(true),
                Err("time"),
            ),
            (
                "2020-01-01 10:00:00.50",
                &moment(false, 6, true),
                &moment(true, 1, false),
                Ok("2020-01-01 10:00:00.5+00"),
            ),
            (
                "2020-01-01 10:00:00.55",
                &moment(false, 6, true),
                &moment(true, 1, false),
                Err("more than 1"),
            ),
            (
                "2020-01-01",
                &day(true),
                &moment(false, 0, false),
                Ok("2020-01-01 00:00:00"),
            ),
            (
                "-10:00:00",
                &clock(0, true),
                &clock(6, false),
                Err("time of day"),
            ),
            (
                "838:00:00",
                &clock(0, true),
                &clock(6, false),
                Err("time of day"),
            ),
            (
                "10:00:00.00",
                &clock(2, true),
                &clock(0, false),
                Ok("10:00:00"),
            ),
            (
                "{\"a\":12345678901234567890123}",
                &json(true),
                &json(false),
                Err("digits"),
            ),
            (
                "{\"a\":18446744073709551615, \"b\": 1.10}",
                &json(true),
                &json(false),
                Ok("{\"a\":18446744073709551615, \"b\": 1.10}"),
            ),
            ("{a}", &TEXT, &json(true), Err("valid JSON")),
            ("x", &TEXT, &Shape::Uuid, Err("UUID")),
        ] {
            match (fit(text, from, to).map(|value| value.text), wanted) {
                (Ok(value), Ok(wanted)) => assert_eq!(value, wanted, "{text} for {to:?}"),
                (Err(error), Err(wanted)) if error.contains(wanted) => {}
                (result, _) => panic!("{text} from {from:?} to {to:?}: {result:?}"),
            }
        }
    }
}
