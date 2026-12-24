//! Values of databases that keep a kind with each of them, whatever the type
//! of the column says.

use std::{borrow::Cow, cmp::Ordering};

use jiff::{ToSpan as _, civil::DateTime};

use super::value::{Meaning, Shape, Value, fit_plain, float, keeps, number};
use crate::{Storage, sqlite::value::Affinity};

/// How such a column is compared with one that only holds what its type says.
pub(super) fn meaning(meant: Option<&Shape>, other: &Shape) -> Option<Meaning> {
    use Shape::*;
    match (meant, other) {
        // Anything can be in there, and text is where dates are kept.
        (None, _) | (Some(Text { .. }), Date { .. } | Time { .. } | Moment { .. }) => {
            other.meaning(other)
        }
        (Some(meant), _) => meant.meaning(other),
    }
}

fn is_number(text: &str) -> bool {
    text.parse::<f64>().is_ok() || matches!(text, "true" | "false")
}

/// The one way to write a value of a known kind. The kind stays if that alone
/// tells it apart from whatever the other side has.
pub(super) fn canonical<'a>(meaning: Meaning, value: Value<'a>, storage: Storage) -> Value<'a> {
    let plain = |text: &str| Value::from(meaning.canonical_text(text).into_owned());
    match (meaning, storage) {
        (Meaning::Stored { affinity }, _) => {
            let stored = affinity.store(&value.text, storage);
            match stored.map(|(text, kind)| (text.into_owned(), kind)) {
                Some((text, kind)) => Value::new(text, Some(kind)),
                None => value,
            }
        }
        (Meaning::Bytes, Storage::Blob) => plain(&value.text),
        (Meaning::Bytes, _) | (_, Storage::Blob | Storage::BrokenText) => value,
        (Meaning::Number | Meaning::Float { .. }, Storage::Text) if !is_number(&value.text) => {
            value
        }
        // More digits than a float has.
        (Meaning::Float { .. }, Storage::Integer) if !keeps(&value.text, false) => value,
        (Meaning::Number | Meaning::Float { .. }, Storage::Real) => plain(infinity(&value.text)),
        (Meaning::Moment | Meaning::Time, Storage::Integer | Storage::Real) => value,
        (Meaning::Moment, Storage::Text) => plain(&moment(&value.text)),
        (Meaning::Time, Storage::Text) => plain(&time(&value.text)),
        _ => plain(&value.text),
    }
}

fn infinity(text: &str) -> &str {
    match text {
        "Inf" => "Infinity",
        "-Inf" => "-Infinity",
        text => text,
    }
}

/// Which of two canonical values comes first, where at least one has a kind.
/// SQLite puts numbers before text and that before blobs.
pub(super) fn order(meaning: Meaning, a: &Value, b: &Value) -> Option<Ordering> {
    let rank = |value: &Value| match (value.storage, meaning) {
        (Some(Storage::Integer | Storage::Real), _) => 0,
        (Some(Storage::Text | Storage::BrokenText), _) => 1,
        (Some(Storage::Blob), _) | (None, Meaning::Bytes) => 2,
        (None, Meaning::Number | Meaning::Float { .. }) => 0,
        (None, _) => 1,
    };
    let ranks = rank(a).cmp(&rank(b));
    if ranks.is_ne() {
        return Some(ranks);
    }
    Some(
        match rank(a) {
            0 => {
                let numbers = order_numbers(&a.text, &b.text)?;
                numbers.then_with(|| a.text.cmp(&b.text))
            }
            _ => bytes(a).cmp(&bytes(b)),
        }
        // 1 and 1.0.
        .then_with(|| {
            a.storage
                .map(Storage::name)
                .cmp(&b.storage.map(Storage::name))
        }),
    )
}

fn bytes<'a>(value: &'a Value) -> Cow<'a, [u8]> {
    match value.storage {
        Some(Storage::Blob | Storage::BrokenText) => {
            let digits = value.text.strip_prefix("0x").unwrap_or(&value.text);
            let (pairs, _) = digits.as_bytes().as_chunks::<2>();
            let byte = |pair: &[u8; 2]| {
                let digit = |byte: u8| char::from(byte).to_digit(16).unwrap_or_default() as u8;
                digit(pair[0]) * 16 + digit(pair[1])
            };
            pairs.iter().map(byte).collect()
        }
        _ => value.text.as_bytes().into(),
    }
}

/// Exact, also between a large whole number and a real one.
fn order_numbers(a: &str, b: &str) -> Option<Ordering> {
    let real = |text: &str| infinity(text).parse::<f64>().ok();
    let mixed = |whole: i64, real: f64| {
        const END: f64 = 9223372036854775808.0;
        if real >= END {
            return Ordering::Less;
        }
        if real < -END {
            return Ordering::Greater;
        }
        let cut = real.trunc();
        whole.cmp(&(cut as i64)).then_with(|| match real - cut {
            rest if rest > 0. => Ordering::Less,
            rest if rest < 0. => Ordering::Greater,
            _ => Ordering::Equal,
        })
    };
    Some(match (a.parse::<i64>(), b.parse::<i64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(a), Err(_)) => mixed(a, real(b)?),
        (Err(_), Ok(b)) => mixed(b, real(a)?).reverse(),
        (Err(_), Err(_)) => real(a)?.partial_cmp(&real(b)?)?,
    })
}

/// A moment as SQLite's own functions understand it, in UTC, and with a space
/// in the middle. Anything else stays as it is.
fn moment(text: &str) -> Cow<'_, str> {
    read_moment(text).map_or(Cow::Borrowed(text), Cow::Owned)
}

fn read_moment(text: &str) -> Option<String> {
    let (day, rest) = text.split_at_checked(10)?;
    let clock = rest.strip_prefix([' ', 'T'])?;
    let day_ends = day.as_bytes();
    if day_ends[4] != b'-' || day_ends[7] != b'-' {
        return None;
    }
    let (clock, minutes) = match clock.strip_suffix(['Z', 'z']) {
        Some(clock) => (clock.trim_end_matches(' '), 0),
        None => match clock.rfind(['+', '-']) {
            Some(at) => (clock[..at].trim_end_matches(' '), offset(&clock[at..])?),
            None => (clock, 0),
        },
    };
    let clock = read_time(clock)?;
    if minutes == 0 {
        return Some(format!("{day} {clock}"));
    }
    let (seconds, fraction) = clock.split_at_checked(8)?;
    let local: DateTime = format!("{day}T{seconds}").parse().ok()?;
    let utc = local.checked_sub(minutes.minutes()).ok()?;
    Some(format!("{}{fraction}", utc.strftime("%Y-%m-%d %H:%M:%S")))
}

/// As SQLite's functions want it, in UTC. `infinity` has no zone, and years
/// before Christ say so at the end.
fn written_moment(text: &str, zone: bool) -> String {
    let (local, had_zone) = match text.strip_suffix("+00") {
        Some(local) => (local, true),
        None => (text, false),
    };
    let is_plain = local.ends_with(|end: char| end.is_ascii_digit());
    let mut written = without_zeros(local);
    if had_zone || zone && is_plain {
        written += "+00:00";
    }
    written
}

/// Without the zeros that some servers add up to the last place of the type.
/// SQLite compares such values as text.
fn without_zeros(text: &str) -> String {
    match text.split_once('.') {
        Some((whole, places)) if places.bytes().all(|byte| byte.is_ascii_digit()) => {
            let places = places.trim_end_matches('0');
            let dot = if places.is_empty() { "" } else { "." };
            format!("{whole}{dot}{places}")
        }
        _ => text.to_owned(),
    }
}

/// `+02`, `+02:30`, or `-0230` in minutes.
fn offset(text: &str) -> Option<i64> {
    let (sign, digits) = text.split_at_checked(1)?;
    let digits = digits.replace(':', "");
    let is_plain = digits.bytes().all(|byte| byte.is_ascii_digit());
    let (hours, minutes) = match (is_plain, digits.len()) {
        (true, 2) => (digits.as_str(), "0"),
        (true, 4) => digits.split_at(2),
        _ => return None,
    };
    let (hours, minutes): (i64, i64) = (hours.parse().ok()?, minutes.parse().ok()?);
    let all = hours * 60 + minutes;
    (minutes < 60 && hours < 24).then_some(if sign == "-" { -all } else { all })
}

/// `10:00` is `10:00:00`.
fn time(text: &str) -> Cow<'_, str> {
    read_time(text).unwrap_or(Cow::Borrowed(text))
}

fn read_time(text: &str) -> Option<Cow<'_, str>> {
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    let is_plain = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<_> = whole.split(':').collect();
    let is_clock = parts.iter().all(|part| part.len() == 2 && is_plain(part));
    match (parts.len(), fraction) {
        _ if !is_clock => None,
        (2, None) => Some(format!("{text}:00").into()),
        (3, None) => Some(text.into()),
        (3, Some(fraction)) if is_plain(fraction) => Some(text.into()),
        _ => None,
    }
}

/// A value for a column that keeps any kind. The error goes on after the
/// value.
pub(super) fn fit_into<'a>(
    value: Value<'a>,
    from: &Shape,
    affinity: Affinity,
) -> Result<Value<'a>, String> {
    let as_text = affinity == Affinity::Text;
    let known = |text: Cow<'a, str>, storage: Storage| Value {
        text,
        storage: Some(storage),
    };
    let text = value.text.clone();
    let made = match (value.storage, from) {
        (Some(_), _) => value,
        (None, Shape::Boolean) => {
            let is_true = number(&text) == "1";
            match as_text {
                true => known(if is_true { "true" } else { "false" }.into(), Storage::Text),
                false => known(if is_true { "1" } else { "0" }.into(), Storage::Integer),
            }
        }
        // With all zeros it was written with.
        (None, Shape::Whole { .. } | Shape::Decimal { .. } | Shape::Float { .. }) if as_text => {
            known(text, Storage::Text)
        }
        (None, Shape::Whole { .. } | Shape::Decimal { .. }) => {
            let digits = number(&text).into_owned();
            let is_finite = !matches!(&*digits, "NaN" | "Infinity" | "-Infinity");
            if digits.parse::<i64>().is_ok() {
                known(digits.into(), Storage::Integer)
            } else if is_finite && keeps(&digits, false) {
                let number = digits.parse::<f64>().unwrap_or_default();
                known(crate::sqlite::value::real(number).into(), Storage::Real)
            } else if affinity == Affinity::None {
                known(text, Storage::Text)
            } else if is_finite {
                return Err("has more digits than SQLite keeps of a number".into());
            } else {
                return Err("isn't a number that this type knows".into());
            }
        }
        (None, Shape::Float { .. }) => match float(&text, false) {
            Some(number) if !number.is_nan() => {
                known(crate::sqlite::value::real(number).into(), Storage::Real)
            }
            // It would become NULL.
            _ => return Err("isn't a number that this type knows".into()),
        },
        (None, Shape::Bytes { .. }) => {
            let digits = text.strip_prefix("\\x").or(text.strip_prefix("0x"));
            let digits = digits.unwrap_or(&text).to_ascii_uppercase();
            known(format!("0x{digits}").into(), Storage::Blob)
        }
        (None, Shape::Moment { zone, .. }) => {
            known(written_moment(&text, *zone).into(), Storage::Text)
        }
        (None, Shape::Time { .. }) => known(without_zeros(&text).into(), Storage::Text),
        (None, Shape::Text { padded: true, .. }) => {
            let text = text.trim_end_matches(' ').to_owned();
            known(text.into(), Storage::Text)
        }
        (None, _) => known(text, Storage::Text),
    };
    let storage = made.storage.unwrap_or(Storage::Text);
    match affinity.store(&made.text, storage) {
        Some((stored, kind)) => Ok(Value::new(stored.into_owned(), Some(kind))),
        None if storage == Storage::Text => {
            Err("is text that this column would turn into another number".into())
        }
        None => Err("has more digits than this type keeps".into()),
    }
}

/// A value from a column that keeps any kind, for one that has to know it.
pub(super) fn fit_out_of<'a>(value: Value<'a>, to: &Shape) -> Result<Value<'a>, String> {
    let from = match value.storage {
        Some(Storage::Integer) => Shape::Whole {
            min: i64::MIN.into(),
            max: i64::MAX.into(),
        },
        Some(Storage::Real) => Shape::Float {
            single: false,
            specials: true,
        },
        Some(Storage::Blob) => {
            if !matches!(to, Shape::Bytes { .. }) {
                return Err("is a blob, which this type can't hold".into());
            }
            Shape::Bytes {
                max: None,
                fixed: false,
                prefix: "0x",
            }
        }
        Some(Storage::BrokenText) => return Err("isn't valid text".into()),
        Some(Storage::Text) | None => Shape::Text {
            chars: None,
            bytes: None,
            padded: false,
            nul: true,
        },
    };
    let text = match (to, value.storage) {
        (Shape::Date { .. } | Shape::Moment { .. }, Some(Storage::Text)) => moment(&value.text),
        (Shape::Decimal { .. }, Some(Storage::Text)) if !is_number(&value.text) => {
            return Err("isn't a number".into());
        }
        (Shape::Time { .. }, Some(Storage::Text)) => time(&value.text),
        (Shape::Decimal { .. } | Shape::Float { .. }, Some(Storage::Real)) => {
            infinity(&value.text).into()
        }
        _ => value.text.as_ref().into(),
    };
    let fitted = match fit_plain(&text, &from, to) {
        // 0.1 in four bytes is 0.1 again, although it is another number.
        Err(_) if matches!((&from, to), (Shape::Float { .. }, Shape::Float { .. })) => {
            let digits = Shape::Decimal {
                size: None,
                specials: true,
            };
            fit_plain(&text, &digits, to)
        }
        fitted => fitted,
    };
    let fitted = fitted?.into_owned();
    Ok(Value::from(fitted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Storage::*;

    fn loose(affinity: Affinity, meant: Option<Shape>) -> Shape {
        Shape::Loose {
            affinity,
            meant: meant.map(Box::new),
        }
    }

    const DOUBLE: Shape = Shape::Float {
        single: false,
        specials: true,
    };
    const SINGLE: Shape = Shape::Float {
        single: true,
        specials: true,
    };
    const DECIMAL: Shape = Shape::Decimal {
        size: None,
        specials: true,
    };
    const MOMENT: Shape = Shape::Moment {
        zone: false,
        places: 6,
        lax: false,
    };
    const BYTES: Shape = Shape::Bytes {
        max: None,
        fixed: false,
        prefix: "\\x",
    };
    const TEXT: Shape = Shape::Text {
        chars: None,
        bytes: None,
        padded: false,
        nul: false,
    };

    #[test]
    fn a_kind_counts() {
        let untyped = loose(Affinity::None, None);
        let number = loose(Affinity::Integer, None);
        for (now, wanted, a, b, same) in [
            (&untyped, &untyped, ("5", Integer), ("5", Text), false),
            (&untyped, &untyped, ("5", Integer), ("5.0", Real), false),
            (&untyped, &untyped, ("0xFF", Blob), ("0xFF", Text), false),
            (
                &untyped,
                &untyped,
                ("0xFF", Blob),
                ("0xFF", BrokenText),
                false,
            ),
            (&untyped, &untyped, ("a", Text), ("a", Text), true),
            // What the column makes of it.
            (&number, &untyped, ("5", Integer), ("5", Text), true),
            (&number, &untyped, ("5", Integer), ("5.0", Real), true),
            (&number, &untyped, ("7", Integer), ("007", Text), false),
        ] {
            let meaning = now.meaning(wanted).unwrap();
            let value = |(text, storage)| Value::new(text, Some(storage));
            assert_eq!(meaning.same(value(a), value(b)), same, "{a:?} {b:?}");
        }
        for (other, a, b, same) in [
            (
                &DOUBLE,
                ("9007199254740993", Integer),
                "9007199254740992",
                false,
            ),
            (
                &DOUBLE,
                ("9007199254740992", Integer),
                "9007199254740992",
                true,
            ),
            (&DOUBLE, ("Inf", Real), "Infinity", true),
            (&DOUBLE, ("5", Text), "5", true),
            (&DOUBLE, ("0x05", Blob), "5", false),
            (&DECIMAL, ("1.5", Real), "1.50", true),
            (&DECIMAL, ("abc", Text), "0", false),
            (&BYTES, ("0xFF", Blob), "\\xff", true),
            (&BYTES, ("0xFF", Text), "\\xff", false),
            (&TEXT, ("0xFF", Blob), "0xFF", false),
            (&TEXT, ("0xFF", BrokenText), "0xFF", false),
            (&TEXT, ("0xFF", Text), "0xFF", true),
            (
                &MOMENT,
                ("2020-01-01T10:00:00Z", Text),
                "2020-01-01 10:00:00",
                true,
            ),
            (
                &MOMENT,
                ("2020-01-01 10:00", Text),
                "2020-01-01 10:00:00",
                true,
            ),
            (
                &MOMENT,
                ("2020-01-01T00:30:00.25+02:00", Text),
                "2019-12-31 22:30:00.250",
                true,
            ),
            (&MOMENT, ("2020-01-01", Text), "2020-01-01 00:00:00", true),
            (
                &MOMENT,
                ("1577836800", Integer),
                "2020-01-01 00:00:00",
                false,
            ),
        ] {
            for (now, wanted) in [(&untyped, other), (other, &untyped)] {
                let meaning = now.meaning(wanted).unwrap();
                assert_eq!(
                    meaning.same(Value::new(a.0, Some(a.1)), b),
                    same,
                    "{a:?} {b}"
                );
                assert_eq!(
                    meaning.same(b, Value::new(a.0, Some(a.1))),
                    same,
                    "{a:?} {b}"
                );
            }
        }
    }

    #[test]
    fn values_go_in_and_out_or_say_why_not() {
        let fit = |value: Value<'static>, from: &Shape, to: &Shape| {
            super::super::value::fit(value, from, to).map(|v| (v.text.into_owned(), v.storage))
        };
        let numeric = loose(Affinity::Numeric, None);
        let text = loose(Affinity::Text, Some(TEXT));
        let untyped = loose(Affinity::None, None);
        for (value, from, to, wanted) in [
            ("t", &Shape::Boolean, &numeric, Some(("1", Integer))),
            ("t", &Shape::Boolean, &text, Some(("true", Text))),
            ("1.50", &DECIMAL, &numeric, Some(("1.5", Real))),
            ("5.00", &DECIMAL, &numeric, Some(("5", Integer))),
            ("1.50", &DECIMAL, &text, Some(("1.50", Text))),
            ("0.12345678901234567890", &DECIMAL, &numeric, None),
            (
                "0.12345678901234567890",
                &DECIMAL,
                &untyped,
                Some(("0.12345678901234567890", Text)),
            ),
            ("18446744073709551615", &DECIMAL, &numeric, None),
            ("NaN", &DECIMAL, &numeric, None),
            ("NaN", &DOUBLE, &untyped, None),
            ("-Infinity", &DOUBLE, &untyped, Some(("-Inf", Real))),
            ("007", &TEXT, &numeric, None),
            ("007", &TEXT, &text, Some(("007", Text))),
            ("a\0b", &TEXT, &text, Some(("a\0b", Text))),
            ("\\x00ff", &BYTES, &text, Some(("0x00FF", Blob))),
        ] {
            let made = fit(value.into(), from, to).ok();
            let wanted = wanted.map(|(text, storage)| (text.to_owned(), Some(storage)));
            assert_eq!(made, wanted, "{value}");
        }
        for (value, to, wanted) in [
            (("5", Integer), &DECIMAL, Some("5")),
            (("Inf", Real), &DOUBLE, Some("Infinity")),
            (("9007199254740993", Integer), &DOUBLE, None),
            (("0x00FF", Blob), &BYTES, Some("\\x00FF")),
            (("0x00FF", Blob), &TEXT, None),
            (("0xFF", BrokenText), &TEXT, None),
            (("a\0b", Text), &TEXT, None),
            (("abc", Text), &DECIMAL, None),
            (
                ("2020-01-01T10:00Z", Text),
                &MOMENT,
                Some("2020-01-01 10:00:00"),
            ),
            (("1577836800", Integer), &MOMENT, None),
            (("5", Integer), &TEXT, Some("5")),
            (("0.1", Real), &SINGLE, Some("0.10000000149011612")),
            (
                ("0.10000000149011612", Real),
                &SINGLE,
                Some("0.10000000149011612"),
            ),
            (("0.30000000000000004", Real), &SINGLE, None),
            (("1.0e+300", Real), &SINGLE, None),
        ] {
            let made = fit(Value::new(value.0, Some(value.1)), &untyped, to).ok();
            assert_eq!(made.map(|(text, _)| text).as_deref(), wanted, "{value:?}");
        }
    }

    #[test]
    fn values_are_sorted_as_sqlite_sorts_them() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "create table t (a);
             insert into t values (1), (1.0), (1.5), (-3), (9007199254740993), \
             (9007199254740992.0), (9223372036854775807), (9223372036854775808.0), (9e999), \
             (-9e999), (-9223372036854775808), (0.1), ('a'), ('A'), ('ä'), ('a' || char(0)), \
             (''), (x''), (x'00'), (x'ff'), (cast(x'61ff' as text)), ('10'), ('9')",
        )
        .unwrap();
        let mut statement = db
            .prepare("select a from t order by a collate binary, typeof(a)")
            .unwrap();
        let rows = statement.query_map([], |row| {
            let (text, storage) = crate::sqlite::value::show(row.get_ref(0)?).unwrap();
            Ok(Value::new(text.into_owned(), Some(storage)))
        });
        let rows: Vec<_> = rows.unwrap().map(Result::unwrap).collect();
        let meaning = Meaning::Stored {
            affinity: Affinity::None,
        };
        for pair in rows.windows(2) {
            let order = meaning.order(&pair[0], &pair[1]);
            assert_eq!(order, Some(Ordering::Less), "{pair:?}");
        }
    }
}
