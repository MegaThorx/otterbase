//! Values as text, and back. SQLite keeps a kind with every value, whatever
//! its column says, so text alone isn't enough to write one again.

use std::{borrow::Cow, fmt::Write as _};

use rusqlite::types::ValueRef;

use crate::Storage;

/// What a column does to the values it is given. See "Type affinity" on
/// sqlite.org.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Affinity {
    Text,
    Numeric,
    Integer,
    Real,
    /// Keeps values as they are.
    None,
}

impl Affinity {
    /// By the rules of SQLite, which look for these words in any type.
    pub fn of(type_name: &str) -> Self {
        let name = type_name.to_ascii_lowercase();
        let has = |word: &str| name.contains(word);
        if has("int") {
            Self::Integer
        } else if has("char") || has("clob") || has("text") {
            Self::Text
        } else if has("blob") || name.trim().is_empty() || name.trim() == "any" {
            Self::None
        } else if has("real") || has("floa") || has("doub") {
            Self::Real
        } else {
            Self::Numeric
        }
    }

    pub fn is_number(self) -> bool {
        matches!(self, Self::Numeric | Self::Integer | Self::Real)
    }

    /// What a column makes of a value that is written to it. `None` if that
    /// would be another one: `007` as a number, or too many digits.
    pub fn store(self, text: &str, storage: Storage) -> Option<(Cow<'_, str>, Storage)> {
        let same = Some((Cow::Borrowed(text), storage));
        let whole = |number: f64| {
            let whole = number as i64;
            let is_whole = whole as f64 == number && whole != i64::MIN && whole != i64::MAX;
            is_whole.then_some(whole)
        };
        match (self, storage) {
            (Self::None, _) | (_, Storage::Blob | Storage::BrokenText) => same,
            (Self::Text, _) => Some((Cow::Borrowed(text), Storage::Text)),
            (_, Storage::Text) if !looks_like_number(text) => same,
            (Self::Real, Storage::Text) => {
                is_plain_real(text).then_some((Cow::Borrowed(text), Storage::Real))
            }
            (_, Storage::Text) if is_plain_integer(text) => {
                Some((Cow::Borrowed(text), Storage::Integer))
            }
            (_, Storage::Text) => {
                let is_kept = is_plain_real(text) && whole(text.parse().ok()?).is_none();
                is_kept.then_some((Cow::Borrowed(text), Storage::Real))
            }
            (Self::Real, Storage::Integer) => {
                let exact: i64 = text.parse().ok()?;
                let number = exact as f64;
                (number as i128 == i128::from(exact))
                    .then(|| (Cow::Owned(real(number)), Storage::Real))
            }
            (Self::Real, Storage::Real) | (_, Storage::Integer) => same,
            (_, Storage::Real) => match text.parse().ok().and_then(whole) {
                Some(number) => Some((Cow::Owned(number.to_string()), Storage::Integer)),
                None => same,
            },
        }
    }
}

/// A value as it is shown. `None` for NULL.
pub(crate) fn show(value: ValueRef<'_>) -> Option<(Cow<'_, str>, Storage)> {
    Some(match value {
        ValueRef::Null => return None,
        ValueRef::Integer(number) => (number.to_string().into(), Storage::Integer),
        ValueRef::Real(number) => (real(number).into(), Storage::Real),
        ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => (text.into(), Storage::Text),
            Err(_) => (hex(bytes).into(), Storage::BrokenText),
        },
        ValueRef::Blob(bytes) => (hex(bytes).into(), Storage::Blob),
    })
}

/// The shortest text that is exactly this number again, in the form that
/// SQLite uses: always with a point, and with an exponent if it is very large
/// or small.
pub(crate) fn real(number: f64) -> String {
    if number.is_infinite() {
        return if number > 0. { "Inf" } else { "-Inf" }.into();
    }
    if number == 0. {
        return "0.0".into();
    }
    let size = number.abs();
    if (1e-4..1e17).contains(&size) {
        let text = number.to_string();
        return match text.contains('.') {
            true => text,
            false => text + ".0",
        };
    }
    let text = format!("{number:e}");
    let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let point = if digits.contains('.') { "" } else { ".0" };
    let (sign, exponent) = match exponent.strip_prefix('-') {
        Some(exponent) => ('-', exponent),
        None => ('+', exponent),
    };
    format!("{digits}{point}e{sign}{exponent:0>2}")
}

pub(super) fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2 + 2);
    text.push_str("0x");
    for byte in bytes {
        let _ = write!(text, "{byte:02X}");
    }
    text
}

/// The digits behind `0x`, if that is what the text is.
pub(super) fn hex_digits(text: &str) -> Option<&str> {
    let digits = text.strip_prefix("0x")?;
    let is_hex = digits.len() % 2 == 0 && digits.bytes().all(|byte| byte.is_ascii_hexdigit());
    is_hex.then_some(digits)
}

/// Whether the text is how a number of SQLite looks, so that nothing is lost
/// by reading it as one: not `007`, `+1`, or more digits than fit.
pub(super) fn is_plain_number(text: &str) -> bool {
    is_plain_integer(text) || is_plain_real(text)
}

pub(super) fn is_plain_integer(text: &str) -> bool {
    text.parse::<i64>()
        .is_ok_and(|number| number.to_string() == text)
}

pub(super) fn is_plain_real(text: &str) -> bool {
    let has_digits = text.bytes().any(|byte| byte.is_ascii_digit());
    has_digits && text.parse::<f64>().is_ok_and(|number| real(number) == text)
}

/// Whether a column for numbers takes a text for one, with spaces around it.
fn looks_like_number(text: &str) -> bool {
    // It reads no further than there, and forgets the rest.
    let text = text.split('\0').next().unwrap_or_default();
    let text = text.trim_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let text = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => {
            let digits = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
            (mantissa, digits)
        }
        None => (text, "0"),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let is_plain = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    is_plain(whole)
        && is_plain(fraction)
        && !(whole.is_empty() && fraction.is_empty())
        && is_plain(exponent)
        && !exponent.is_empty()
}

/// Whether a column for numbers would keep all of a number, however it is
/// written: `12.50` is 12.5, but of 20 digits some get lost. Text that isn't a
/// number stays as it is.
pub(super) fn keeps_number(text: &str) -> bool {
    let Some(wanted) = digits(text.trim()) else {
        return true;
    };
    if text.trim().parse::<i64>().is_ok() {
        return true;
    }
    match text.trim().parse::<f64>() {
        Ok(number) if number.is_finite() => digits(&real(number)) == Some(wanted),
        _ => false,
    }
}

/// Sign, digits without zeros around them, and the place of the point.
fn digits(text: &str) -> Option<(bool, String, i64)> {
    let (is_negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (mantissa, exponent) = match rest.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
        None => (rest, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{whole}{fraction}");
    if all.is_empty() || !all.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let trimmed = all.trim_start_matches('0');
    let leading = (all.len() - trimmed.len()) as i64;
    let point = whole.len() as i64 - leading + exponent;
    let trimmed = trimmed.trim_end_matches('0');
    Some(match trimmed.is_empty() {
        true => (false, String::new(), 0),
        false => (is_negative, trimmed.to_owned(), point),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_look_as_in_sqlite_and_lose_nothing() {
        for (number, text) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (0.1 + 0.2, "0.30000000000000004"),
            (-2.5, "-2.5"),
            (0.0001, "0.0001"),
            (0.00001, "1.0e-05"),
            (1.5e-7, "1.5e-07"),
            (1e16, "10000000000000000.0"),
            (1e17, "1.0e+17"),
            (1.25e18, "1.25e+18"),
            (1e300, "1.0e+300"),
            (f64::INFINITY, "Inf"),
            (-0.0, "0.0"),
        ] {
            assert_eq!(real(number), text);
        }
        let db = rusqlite::Connection::open_in_memory().unwrap();
        let mut seed = 7u64;
        for _ in 0..20_000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let number = f64::from_bits(seed);
            if !number.is_finite() {
                continue;
            }
            let text = real(number);
            assert_eq!(text.parse::<f64>().unwrap(), number);
            let read: f64 = db
                .query_row(&format!("select {text}"), [], |row| row.get(0))
                .unwrap();
            assert_eq!(read, number, "{text}");
        }
    }

    #[test]
    fn finds_affinities_by_the_rules() {
        for (name, affinity) in [
            ("INT", Affinity::Integer),
            ("bigint unsigned", Affinity::Integer),
            // The famous exceptions.
            ("FLOATING POINT", Affinity::Integer),
            ("STRING", Affinity::Numeric),
            ("varchar(20)", Affinity::Text),
            ("", Affinity::None),
            ("BLOB", Affinity::None),
            ("ANY", Affinity::None),
            ("double", Affinity::Real),
            ("decimal(10,2)", Affinity::Numeric),
            ("date", Affinity::Numeric),
        ] {
            assert_eq!(Affinity::of(name), affinity, "{name}");
        }
    }

    #[test]
    fn stores_what_sqlite_stores() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        let types = [
            ("text", Affinity::Text),
            ("numeric", Affinity::Numeric),
            ("integer", Affinity::Integer),
            ("real", Affinity::Real),
            ("", Affinity::None),
        ];
        let columns = types.iter().enumerate();
        let columns: Vec<_> = columns
            .map(|(ix, (name, _))| format!("c{ix} {name}"))
            .collect();
        db.execute_batch(&format!("create table t ({})", columns.join(", ")))
            .unwrap();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        for text in [
            "",
            " ",
            "7",
            "007",
            " 7",
            "7 ",
            "7\u{a0}",
            "\x0b7",
            "+7",
            "-7",
            "-0",
            "7.0",
            "1.5",
            "1.50",
            ".5",
            "5.",
            ".",
            "1e3",
            "1e",
            "1e+",
            "e5",
            "1.0e+17",
            "1.0e+300",
            "1e999",
            "1e99999999999999999999",
            "Inf",
            "NaN",
            "0x10",
            "abc",
            "7\0",
            "7\0abc",
            "7\0\0",
            "7 \0",
            "7\0 ",
            "a\0",
            "2020-01-01",
            "10:00",
            "9223372036854775807",
            "9223372036854775808",
            "-9223372036854775808",
            "9007199254740993",
            "0.1",
            "0.30000000000000004",
            "0.12345678901234567890",
            "1_000",
            "1 2",
            "--1",
            "ä",
            "4503599627370497.5",
            "10000000000000000.0",
            "true",
        ] {
            values.push(text.to_owned().into());
        }
        for number in [
            0,
            1,
            -7,
            i64::MAX,
            i64::MIN,
            (1 << 53) + 1,
            1 << 53,
            i64::MAX - 1,
        ] {
            values.push(number.into());
        }
        let mut reals = vec![
            0.0,
            -0.0,
            1.0,
            1.5,
            -2.0,
            1e15,
            1e18,
            9.2e18,
            9.3e18,
            1e300,
            0.1 + 0.2,
            5e-324,
            f64::INFINITY,
            f64::NEG_INFINITY,
            -9223372036854775808.0,
            9223372036854775807.0,
            9007199254740993.0,
            2251799813685248.0,
            4503599627370496.0,
        ];
        let mut seed = 11_u64;
        for _ in 0..3000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            reals.push(f64::from_bits(seed));
            reals.push((seed >> 40) as f64 / 8.0);
            reals.push((seed >> (seed % 60)) as f64);
        }
        values.extend(reals.into_iter().filter(|r| !r.is_nan()).map(Into::into));
        values.push(vec![b'7'].into());
        let mut refused = 0;
        for value in values {
            for (ix, (name, affinity)) in types.iter().enumerate() {
                db.execute("delete from t", []).unwrap();
                db.execute(&format!("insert into t (c{ix}) values (?)"), [&value])
                    .unwrap();
                let read = |sql: &str| {
                    db.query_row(sql, [], |row| {
                        let (text, storage) = show(row.get_ref(0)?).unwrap();
                        Ok((text.into_owned(), storage))
                    })
                    .unwrap()
                };
                let kept = read(&format!("select c{ix} from t"));
                let (text, storage) = show((&value).into()).unwrap();
                match affinity.store(&text, storage) {
                    // SQLite would round, or write other digits.
                    None => {
                        refused += 1;
                        assert_ne!(
                            kept,
                            (text.clone().into_owned(), storage),
                            "{text} in {name}"
                        );
                    }
                    // Its own text of a number can have fewer digits, so that
                    // is never left to it.
                    Some(stored) if *affinity == Affinity::Text && storage == Storage::Real => {
                        assert_eq!(stored, (text.clone(), Storage::Text));
                    }
                    Some((stored, kind)) => {
                        assert_eq!((stored.into_owned(), kind), kept, "{text} in {name}");
                    }
                }
            }
        }
        assert!(refused > 20);
    }

    #[test]
    fn knows_which_numbers_fit() {
        for text in [
            "1",
            "12.50",
            "007",
            "1e3",
            "-0.10",
            "abc",
            "",
            "9223372036854775807",
        ] {
            assert!(keeps_number(text), "{text}");
        }
        for text in ["92233720368547758079", "0.12345678901234567890", "1e999"] {
            assert!(!keeps_number(text), "{text}");
        }
        assert!(is_plain_number("12") && is_plain_number("1.5") && is_plain_number("-3"));
        for text in [
            "012",
            "1.50",
            "+1",
            "1e3",
            " 1",
            "Inf",
            "",
            "12345678901234567890",
        ] {
            assert!(!is_plain_number(text), "{text}");
        }
    }
}
