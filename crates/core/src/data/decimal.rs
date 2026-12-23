use std::{cmp::Ordering, fmt, str::FromStr};

use num_bigint::{BigInt, BigUint, Sign};

/// Larger exponents can't be written out as digits.
const MAX_EXPONENT: i64 = 20_000;

/// A number of any size, without rounding.
#[derive(Debug, Clone, Default)]
pub struct Decimal {
    /// The number times 10 to the power of `scale`.
    digits: BigInt,
    /// Digits after the point.
    scale: u32,
}

/// The text isn't a plain number. `NaN` and `Infinity` aren't either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotDecimal;

fn power(exponent: u32) -> BigInt {
    BigInt::from(10u8).pow(exponent)
}

impl FromStr for Decimal {
    type Err = NotDecimal;

    fn from_str(text: &str) -> Result<Self, NotDecimal> {
        let (negative, text) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, text),
        };
        let (number, exponent) = match text.split_once(['e', 'E']) {
            Some((number, exponent)) => (number, exponent.parse().map_err(|_| NotDecimal)?),
            None => (text, 0i64),
        };
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        let is_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        if whole.len() + fraction.len() == 0
            || !is_digits(whole)
            || !is_digits(fraction)
            || exponent.abs() > MAX_EXPONENT
        {
            return Err(NotDecimal);
        }
        let joined = [whole, fraction].concat();
        let magnitude = BigUint::parse_bytes(joined.as_bytes(), 10).ok_or(NotDecimal)?;
        let sign = if negative { Sign::Minus } else { Sign::Plus };
        let mut digits = BigInt::from_biguint(sign, magnitude);
        let scale = fraction.len() as i64 - exponent;
        if scale < 0 {
            digits *= power(scale.unsigned_abs() as u32);
        }
        Ok(Self {
            digits,
            scale: u32::try_from(scale.max(0)).map_err(|_| NotDecimal)?,
        })
    }
}

impl Decimal {
    /// `digits` times 10 to the power of -`scale`.
    pub fn new(digits: impl Into<BigInt>, scale: u32) -> Self {
        Self {
            digits: digits.into(),
            scale,
        }
    }

    fn at_scale(&self, scale: u32) -> BigInt {
        &self.digits * power(scale - self.scale)
    }

    pub fn add(&mut self, other: &Self) {
        if other.scale > self.scale {
            self.digits = self.at_scale(other.scale);
            self.scale = other.scale;
        }
        if other.scale == self.scale {
            self.digits += &other.digits;
        } else {
            self.digits += other.at_scale(self.scale);
        }
    }

    /// Divides, rounding half away from zero to `places` more digits than
    /// this number has.
    pub fn divide(&self, by: u64, places: u32) -> Self {
        let scaled: BigInt = &self.digits * power(places) * 2;
        let by = BigInt::from(by.max(1));
        let half = match scaled.sign() {
            Sign::Minus => -&by,
            _ => by.clone(),
        };
        Self {
            digits: (scaled + half) / (by * 2),
            scale: self.scale + places,
        }
    }

    /// Without zeros at the end of the fraction.
    pub fn trimmed(mut self) -> Self {
        let ten = BigInt::from(10u8);
        while self.scale > 0 && (&self.digits % &ten).sign() == Sign::NoSign {
            self.digits /= &ten;
            self.scale -= 1;
        }
        self
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.digits.sign() == Sign::Minus {
            f.write_str("-")?;
        }
        let digits = self.digits.magnitude().to_string();
        let scale = self.scale as usize;
        if scale == 0 {
            return f.write_str(&digits);
        }
        let digits = format!("{digits:0>width$}", width = scale + 1);
        let (whole, fraction) = digits.split_at(digits.len() - scale);
        write!(f, "{whole}.{fraction}")
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.scale.cmp(&other.scale) {
            Ordering::Equal => self.digits.cmp(&other.digits),
            Ordering::Less => self.at_scale(other.scale).cmp(&other.digits),
            Ordering::Greater => self.digits.cmp(&other.at_scale(self.scale)),
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Decimal {}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    #[test]
    fn reads_and_writes() {
        for (text, written) in [
            ("0", "0"),
            ("-0.00", "0.00"),
            ("12.50", "12.50"),
            ("-.5", "-0.5"),
            ("1e+20", "100000000000000000000"),
            ("1.5e-3", "0.0015"),
            ("-0.05", "-0.05"),
        ] {
            assert_eq!(decimal(text).to_string(), written, "{text}");
        }
        for text in [
            "",
            "-",
            ".",
            "NaN",
            "Infinity",
            "1,5",
            "$1",
            "1e",
            "1e99999999",
        ] {
            assert!(text.parse::<Decimal>().is_err(), "{text}");
        }
    }

    #[test]
    fn adds_without_rounding() {
        let mut sum = Decimal::default();
        for _ in 0..10 {
            sum.add(&decimal("0.1"));
        }
        assert_eq!(sum.to_string(), "1.0");
        sum.add(&decimal(
            "99999999999999999999999999999.00000000000000000001",
        ));
        assert_eq!(
            sum.to_string(),
            "100000000000000000000000000000.00000000000000000001"
        );
        sum.add(&decimal("-1"));
        assert_eq!(
            sum.to_string(),
            "99999999999999999999999999999.00000000000000000001"
        );
    }

    #[test]
    fn divides_and_rounds() {
        let divide = |text: &str, by| decimal(text).divide(by, 4).trimmed().to_string();
        assert_eq!(divide("10", 4), "2.5");
        assert_eq!(divide("2", 3), "0.6667");
        assert_eq!(divide("-2", 3), "-0.6667");
        assert_eq!(divide("100", 1), "100");
    }

    #[test]
    fn compares_across_scales() {
        assert_eq!(decimal("1.10"), decimal("1.1"));
        assert!(decimal("-2") < decimal("-1.999"));
        assert!(decimal("10") > decimal("9.99"));
    }
}
