//! Values as people and programs write them, turned into what databases read.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::super::read::CellKind;
use crate::{
    TypeCategory,
    data::{ArrayText, ArrayValue, json, to_utc, write_array},
};

/// How values are written in a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ValueOptions {
    pub decimal: char,
    /// Between groups of three digits.
    pub thousands: Option<char>,
    /// For dates that don't start with the year.
    pub dates: DateOrder,
    /// Leaves out space around text.
    pub trim: bool,
    /// Empty text is NULL in text columns as well. In others it always is.
    pub empty_is_null: bool,
}

impl Default for ValueOptions {
    fn default() -> Self {
        Self {
            decimal: '.',
            thousands: None,
            dates: DateOrder::default(),
            trim: false,
            empty_is_null: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateOrder {
    #[default]
    DayMonthYear,
    MonthDayYear,
}

/// What a value is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub type_name: String,
    pub category: TypeCategory,
    /// Text with quotes is a JSON string, not JSON as text.
    pub from_json: bool,
    /// The column takes other values as well, and keeps them as they are.
    pub dynamic: bool,
}

/// The value as the database reads it, `None` for NULL. The error says what is
/// wrong with it and goes on after its text.
pub fn convert<'a>(
    text: &'a str,
    kind: CellKind,
    wanted: &Wanted,
    options: &ValueOptions,
) -> Result<Option<Cow<'a, str>>, String> {
    if kind == CellKind::Missing {
        return Ok(None);
    }
    if wanted.dynamic && wanted.category != TypeCategory::Text {
        return dynamic(text, kind, wanted, options);
    }
    let is_text = matches!(wanted.category, TypeCategory::Text);
    let trimmed = text.trim();
    if trimmed.is_empty() && !is_text && wanted.category != TypeCategory::Other {
        return Ok(None);
    }
    if text.is_empty() && options.empty_is_null {
        return Ok(None);
    }
    let base = wanted
        .type_name
        .split('(')
        .next()
        .unwrap_or_default()
        .trim_end_matches(" zerofill")
        .trim_end_matches(" unsigned")
        .trim();
    let value = match wanted.category {
        // All there is for them in MySQL.
        TypeCategory::Number if base == "tinyint" && boolean_word(trimmed).is_some() => {
            let is_true = boolean_word(trimmed).unwrap_or_default();
            Cow::Borrowed(if is_true { "1" } else { "0" })
        }
        TypeCategory::Number if base != "money" => {
            let number = match kind {
                CellKind::Exact => Cow::Borrowed(trimmed),
                _ => number(trimmed, options).ok_or("isn't a number")?,
            };
            whole(number, base, wanted.type_name.contains("unsigned"))?
        }
        TypeCategory::Boolean => match boolean(trimmed) {
            Some(value) => Cow::Borrowed(if value { "true" } else { "false" }),
            None => return Err("is neither true nor false".into()),
        },
        TypeCategory::DateTime => date_time(trimmed, base, options.dates)?,
        TypeCategory::Json if wanted.from_json && kind == CellKind::Quoted => {
            Cow::Owned(serde_json::to_string(text).unwrap_or_default())
        }
        TypeCategory::Json => match json::check(text) {
            Ok(()) => Cow::Borrowed(text),
            Err(_) => return Err("isn't valid JSON".into()),
        },
        TypeCategory::Array if kind == CellKind::Exact && trimmed.starts_with('[') => {
            let items = list(trimmed).ok_or("isn't a list")?;
            let array = ArrayText {
                bounds: None,
                items,
            };
            Cow::Owned(write_array(&array, ','))
        }
        TypeCategory::Text if options.trim => Cow::Borrowed(trimmed),
        _ => Cow::Borrowed(text),
    };
    Ok(Some(value))
}

/// For a column whose type is little more than a recommendation. What it says
/// decides how text is read, not what is refused.
fn dynamic<'a>(
    text: &'a str,
    kind: CellKind,
    wanted: &Wanted,
    options: &ValueOptions,
) -> Result<Option<Cow<'a, str>>, String> {
    let trimmed = text.trim();
    let is_empty = trimmed.is_empty();
    if is_empty && (kind != CellKind::Quoted || options.empty_is_null) {
        return Ok(None);
    }
    let base = wanted.type_name.split('(').next().unwrap_or_default();
    let base = base.trim().to_ascii_lowercase();
    let is_sure = kind == CellKind::Exact;
    let value = match wanted.category {
        _ if is_empty => Cow::Borrowed(text),
        TypeCategory::Number => {
            let word = trimmed.trim_start_matches(['-', '+']).to_ascii_lowercase();
            let is_boolean = matches!(&*base, "boolean" | "bool" | "bit");
            match boolean_word(trimmed) {
                Some(is_true) if is_boolean || is_sure => {
                    Cow::Borrowed(if is_true { "1" } else { "0" })
                }
                _ if matches!(&*word, "inf" | "infinity") => {
                    Cow::Borrowed(if trimmed.starts_with('-') {
                        "-Inf"
                    } else {
                        "Inf"
                    })
                }
                _ if word == "nan" => return Err("isn't a number".into()),
                _ if is_sure => Cow::Borrowed(trimmed),
                _ => number(trimmed, options).ok_or("isn't a number")?,
            }
        }
        // Seconds since 1970, Julian days, and what starts with the year are
        // all fine. Only other ways to write a date would be of no use.
        TypeCategory::DateTime => match date(trimmed, options.dates) {
            Some((date, rest)) if !trimmed.starts_with(&date[..4]) => match rest {
                "" => Cow::Owned(date),
                rest => Cow::Owned(format!("{date} {rest}")),
            },
            _ => Cow::Borrowed(text),
        },
        TypeCategory::Json if wanted.from_json && kind == CellKind::Quoted => {
            Cow::Owned(serde_json::to_string(text).unwrap_or_default())
        }
        TypeCategory::Json if json::check(text).is_err() && !text.starts_with("0x") => {
            return Err("isn't valid JSON".into());
        }
        _ => Cow::Borrowed(text),
    };
    Ok(Some(value))
}

fn list(text: &str) -> Option<Vec<ArrayValue>> {
    let items: Vec<&RawValue> = serde_json::from_str(text).ok()?;
    let item = |item: &RawValue| {
        let text = item.get();
        Some(match text.as_bytes().first()? {
            b'[' => ArrayValue::List(list(text)?),
            b'"' => ArrayValue::Item(serde_json::from_str(text).ok()?),
            b'n' => ArrayValue::Null,
            _ => ArrayValue::Item(text.to_owned()),
        })
    };
    items.into_iter().map(item).collect()
}

/// The number with a point and without anything between the digits.
pub(super) fn number<'a>(text: &'a str, options: &ValueOptions) -> Option<Cow<'a, str>> {
    if is_number(text) && (options.decimal == '.' || !text.contains('.')) {
        return Some(Cow::Borrowed(text));
    }
    if matches!(
        text.to_ascii_lowercase().trim_start_matches(['-', '+']),
        "nan" | "infinity" | "inf"
    ) {
        return Some(Cow::Borrowed(text));
    }
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", text.strip_prefix('+').unwrap_or(text)),
    };
    let (digits, exponent) = match digits.find(['e', 'E']) {
        Some(at) => digits.split_at(at),
        None => (digits, ""),
    };
    let (whole, fraction) = match digits.split_once(options.decimal) {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (digits, None),
    };
    let is_space = |c: char| matches!(c, ' ' | '\u{a0}' | '\u{202f}');
    let mut out = String::from(sign);
    match options.thousands {
        Some(separator) => {
            let is_separator = |c: char| c == separator || (is_space(separator) && is_space(c));
            let groups: Vec<_> = whole.split(is_separator).collect();
            // `1.2` is no way to write twelve.
            let fits = |(ix, group): (usize, &&str)| match ix {
                0 => (1..=3).contains(&group.len()) || groups.len() == 1,
                _ => group.len() == 3,
            };
            if !groups.iter().enumerate().all(fits) {
                return None;
            }
            out.extend(groups);
        }
        None => out.push_str(whole),
    }
    if let Some(fraction) = fraction {
        out.push('.');
        out.push_str(fraction);
    }
    out.push_str(exponent);
    is_number(&out).then_some(Cow::Owned(out))
}

fn is_number(text: &str) -> bool {
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (digits, exponent) = match digits.split_once(['e', 'E']) {
        Some((digits, exponent)) => {
            let exponent = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
            (digits, exponent)
        }
        None => (digits, "0"),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let all_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    all_digits(whole)
        && all_digits(fraction)
        && !(whole.is_empty() && fraction.is_empty())
        && all_digits(exponent)
        && !exponent.is_empty()
}

/// Checks integers here, for a clearer error, and accepts `12.00` as 12.
fn whole<'a>(number: Cow<'a, str>, base: &str, is_unsigned: bool) -> Result<Cow<'a, str>, String> {
    let range = match base {
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" if is_unsigned => {
            let bits = match base {
                "tinyint" => 8,
                "smallint" => 16,
                "mediumint" => 24,
                "bigint" => 64,
                _ => 32,
            };
            0..=(1_i128 << bits) - 1
        }
        "tinyint" => -128..=127,
        "mediumint" => -(1 << 23)..=(1 << 23) - 1,
        "smallint" | "int2" => i16::MIN.into()..=i16::MAX.into(),
        "integer" | "int4" | "int" => i32::MIN.into()..=i32::MAX.into(),
        "bigint" | "int8" => i64::MIN.into()..=i64::MAX.into(),
        _ => return Ok(number),
    };
    let number = match number.split_once('.') {
        Some((whole, fraction)) if fraction.bytes().all(|b| b == b'0') && !whole.is_empty() => {
            Cow::Owned(whole.to_owned())
        }
        Some(_) => return Err("isn't a whole number".into()),
        None => number,
    };
    match number.parse::<i128>() {
        Ok(value) if range.contains(&value) => Ok(number),
        _ if number.contains(['e', 'E', 'n', 'N']) => Err("isn't a whole number".into()),
        _ => Err(format!("is out of range for {base}")),
    }
}

/// One that isn't a number.
fn boolean_word(text: &str) -> Option<bool> {
    boolean(text).filter(|_| !is_number(text))
}

pub(super) fn boolean(text: &str) -> Option<bool> {
    match text.to_lowercase().as_str() {
        "true" | "t" | "yes" | "y" | "on" | "1" | "ja" | "j" | "wahr" | "oui" | "vrai" | "si"
        | "sí" | "x" => Some(true),
        "false" | "f" | "no" | "n" | "off" | "0" | "nein" | "falsch" | "non" | "faux" => {
            Some(false)
        }
        _ => None,
    }
}

/// The parts of a date with numbers only, as `2025-12-24`, and what follows.
pub(super) fn date(text: &str, order: DateOrder) -> Option<(String, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit() && !matches!(c, '.' | '/' | '-'))
        .unwrap_or(text.len());
    let (date, rest) = text.split_at(end);
    let mut parts = date.trim_end_matches('.').split(['.', '/', '-']);
    let (first, second, third) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let (year, month, day) = match (first.len(), third.len()) {
        (4, 1..=2) => (first, second, third),
        (1..=2, 2 | 4) => match order {
            DateOrder::DayMonthYear => (third, second, first),
            DateOrder::MonthDayYear => (third, first, second),
        },
        _ => return None,
    };
    let number = |text: &str| text.parse::<i16>().ok();
    let year = match (number(year)?, year.len()) {
        (year @ 0..=68, 2) => year + 2000,
        (year, 2) => year + 1900,
        (year, _) => year,
    };
    let (month, day) = (
        i8::try_from(number(month)?).ok()?,
        i8::try_from(number(day)?).ok()?,
    );
    let date = jiff::civil::Date::new(year, month, day).ok()?;
    let rest = rest.strip_prefix('T').unwrap_or(rest);
    Some((
        format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()),
        rest.trim_start_matches(',').trim(),
    ))
}

fn date_time<'a>(text: &'a str, base: &str, order: DateOrder) -> Result<Cow<'a, str>, String> {
    if base.starts_with("time") && !base.starts_with("timestamp") {
        // A time of day. The server knows every way to write one.
        return Ok(Cow::Borrowed(text));
    }
    let Some((date, rest)) = date(text, order) else {
        let only_numbers = text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'/' | b'-'));
        return match only_numbers {
            true => Err("isn't a date".into()),
            // Such as `infinity` or `24 December 2025`.
            false => Ok(Cow::Borrowed(text)),
        };
    };
    if rest.is_empty() {
        return Ok(Cow::Owned(date));
    }
    let has_time = rest.bytes().any(|byte| (b'1'..=b'9').contains(&byte));
    if base == "date" && rest.starts_with(|c: char| c.is_ascii_digit()) {
        return match has_time {
            true => Err("has a time, which the column can't hold".into()),
            false => Ok(Cow::Owned(date)),
        };
    }
    let value = format!("{date} {rest}");
    // The one type that has no idea of zones, and it varies whether the server
    // reads them.
    match to_utc(&value).filter(|_| base == "datetime") {
        Some(utc) => Ok(Cow::Owned(utc)),
        None => Ok(Cow::Owned(value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(type_name: &str, category: TypeCategory) -> Wanted {
        Wanted {
            type_name: type_name.into(),
            category,
            from_json: false,
            dynamic: false,
        }
    }

    fn plain(text: &str, wanted: &Wanted, options: &ValueOptions) -> Result<String, String> {
        let value = convert(text, CellKind::Plain, wanted, options)?;
        Ok(value.map_or("NULL".into(), Cow::into_owned))
    }

    #[test]
    fn numbers_from_different_countries() {
        let numeric = wanted("numeric(20,2)", TypeCategory::Number);
        let with = |decimal, thousands| ValueOptions {
            decimal,
            thousands,
            ..ValueOptions::default()
        };
        let ok = |text, options: &ValueOptions| plain(text, &numeric, options).unwrap();
        let german = with(',', Some('.'));
        assert_eq!(ok("-1.234.567,80", &german), "-1234567.80");
        assert_eq!(ok("12", &german), "12");
        assert_eq!(ok("1234,5", &german), "1234.5");
        assert!(plain("1.5", &numeric, &german).is_err());
        assert_eq!(ok("1\u{a0}234,5", &with(',', Some(' '))), "1234.5");
        let plain_options = with('.', None);
        for text in [
            "1",
            "+1.50",
            ".5",
            "1e-7",
            "12345678901234567890.10",
            "NaN",
            "-Infinity",
        ] {
            assert_eq!(ok(text, &plain_options), text);
        }
        for text in ["1,5", "0x1", "1 2", "-", "1.2.3", "e5"] {
            assert!(plain(text, &numeric, &plain_options).is_err(), "{text}");
        }
        assert_eq!(ok(" ", &plain_options), "NULL");
    }

    #[test]
    fn whole_numbers_are_checked() {
        let options = ValueOptions::default();
        let small = wanted("smallint", TypeCategory::Number);
        assert_eq!(plain("12.00", &small, &options).unwrap(), "12");
        assert_eq!(
            plain("1.5", &small, &options).unwrap_err(),
            "isn't a whole number"
        );
        let error = plain("40000", &small, &options).unwrap_err();
        assert_eq!(error, "is out of range for smallint");
        for (text, name) in [
            ("-1", "int unsigned"),
            ("128", "tinyint"),
            ("8388608", "mediumint"),
        ] {
            assert!(plain(text, &wanted(name, TypeCategory::Number), &options).is_err());
        }
        let huge = wanted("bigint unsigned", TypeCategory::Number);
        let largest = "18446744073709551615";
        assert_eq!(plain(largest, &huge, &options).unwrap(), largest);
        let big = wanted("bigint", TypeCategory::Number);
        assert_eq!(
            plain("-9223372036854775808", &big, &options).unwrap(),
            "-9223372036854775808"
        );
    }

    #[test]
    fn dates_in_any_order() {
        let day = ValueOptions::default();
        let month = ValueOptions {
            dates: DateOrder::MonthDayYear,
            ..ValueOptions::default()
        };
        let date = wanted("date", TypeCategory::DateTime);
        let stamp = wanted("timestamp(3) without time zone", TypeCategory::DateTime);
        assert_eq!(plain("24.12.2025", &date, &day).unwrap(), "2025-12-24");
        assert_eq!(plain("1/2/99", &date, &day).unwrap(), "1999-02-01");
        assert_eq!(plain("1/2/99", &date, &month).unwrap(), "1999-01-02");
        assert_eq!(plain("2025-12-24", &date, &month).unwrap(), "2025-12-24");
        assert_eq!(
            plain("2025-12-24 00:00:00", &date, &day).unwrap(),
            "2025-12-24"
        );
        assert!(plain("2025-12-24 10:00", &date, &day).is_err());
        assert!(plain("31.2.2025", &date, &day).is_err());
        assert!(plain("12/24/2025", &date, &day).is_err());
        assert_eq!(plain("infinity", &date, &day).unwrap(), "infinity");
        assert_eq!(
            plain("0044-03-15 BC", &date, &day).unwrap(),
            "0044-03-15 BC"
        );
        assert_eq!(
            plain("24.12.2025, 8:05 PM", &stamp, &day).unwrap(),
            "2025-12-24 8:05 PM"
        );
        assert_eq!(
            plain("2025-12-24T10:00:00.123456Z", &stamp, &day).unwrap(),
            "2025-12-24 10:00:00.123456Z"
        );
        let plain_time = wanted("datetime(6)", TypeCategory::DateTime);
        assert_eq!(
            plain("2025-12-24T10:00:00.5+02:00", &plain_time, &day).unwrap(),
            "2025-12-24 08:00:00.5"
        );
        let time = wanted("time", TypeCategory::DateTime);
        assert_eq!(plain("10:15", &time, &day).unwrap(), "10:15");
    }

    #[test]
    fn json_and_lists() {
        let options = ValueOptions::default();
        let mut json = wanted("jsonb", TypeCategory::Json);
        assert_eq!(
            plain("{\"a\": 1.0}", &json, &options).unwrap(),
            "{\"a\": 1.0}"
        );
        assert!(plain("otter", &json, &options).is_err());
        json.from_json = true;
        let text = convert("a\"b", CellKind::Quoted, &json, &options);
        assert_eq!(text.unwrap().unwrap(), "\"a\\\"b\"");
        let array = wanted("text[]", TypeCategory::Array);
        let list = convert(
            "[\"a b\",null,\"NULL\",[1.10]]",
            CellKind::Exact,
            &array,
            &options,
        );
        assert_eq!(list.unwrap().unwrap(), "{\"a b\",NULL,\"NULL\",{1.10}}");
        assert_eq!(plain("{1,2}", &array, &options).unwrap(), "{1,2}");
    }

    #[test]
    fn empty_text_and_booleans() {
        let options = ValueOptions::default();
        let text = wanted("text", TypeCategory::Text);
        assert_eq!(plain("", &text, &options).unwrap(), "");
        assert_eq!(plain(" a ", &text, &options).unwrap(), " a ");
        let other = ValueOptions {
            trim: true,
            empty_is_null: true,
            ..options.clone()
        };
        assert_eq!(plain("", &text, &other).unwrap(), "NULL");
        assert_eq!(plain(" a ", &text, &other).unwrap(), "a");
        let tiny = wanted("tinyint(1)", TypeCategory::Number);
        assert_eq!(plain("Yes", &tiny, &options).unwrap(), "1");
        assert_eq!(plain("false", &tiny, &options).unwrap(), "0");
        assert_eq!(plain("7", &tiny, &options).unwrap(), "7");
        assert!(plain("maybe", &tiny, &options).is_err());
        let boolean = wanted("bool", TypeCategory::Boolean);
        assert_eq!(plain("Ja", &boolean, &options).unwrap(), "true");
        assert!(plain("maybe", &boolean, &options).is_err());
    }
}
