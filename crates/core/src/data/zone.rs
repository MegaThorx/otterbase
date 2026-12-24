//! Times that say how far they are from UTC, for databases that don't read
//! that.

/// `2025-12-24 10:00:00` and `+02:00` for a time that ends in `+02`, `+0200`,
/// `+02:00`, or `Z`.
pub fn split_offset(text: &str) -> Option<(&str, String)> {
    let text = text.trim();
    // Behind the time, as dates have such signs as well.
    let time = text.find(':')?;
    let end = match text.strip_suffix(['Z', 'z']) {
        Some(local) => return Some((local.trim_end(), "+00:00".into())),
        None => time + text[time..].find(['+', '-'])?,
    };
    let (local, offset) = text.split_at(end);
    let digits: String = offset[1..].chars().filter(|c| *c != ':').collect();
    let is_fine = digits.bytes().all(|byte| byte.is_ascii_digit());
    let (hours, minutes) = match digits.len() {
        2 if is_fine => (&digits[..], "00"),
        4 if is_fine => digits.split_at(2),
        _ => return None,
    };
    Some((
        local.trim_end(),
        format!("{}{hours}:{minutes}", &offset[..1]),
    ))
}

/// The same moment in UTC, without saying so. `None` for a time without an
/// offset, or one that nobody can read.
pub fn to_utc(text: &str) -> Option<String> {
    let (local, offset) = split_offset(text)?;
    let time: jiff::civil::DateTime = local.parse().ok()?;
    let part = |range: std::ops::Range<usize>| offset.get(range)?.parse::<i64>().ok();
    let minutes = part(1..3)? * 60 + part(4..6)?;
    let minutes = if offset.starts_with('-') {
        -minutes
    } else {
        minutes
    };
    let utc = time.checked_sub(jiff::Span::new().minutes(minutes)).ok()?;
    Some(utc.to_string().replace('T', " "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_with_an_offset() {
        let utc = |text| to_utc(text);
        let is = |text: &str| Some(text.to_owned());
        assert_eq!(utc("2025-12-24 10:00:00+02"), is("2025-12-24 08:00:00"));
        assert_eq!(
            utc("2025-12-24T00:30:00.5+0530"),
            is("2025-12-23 19:00:00.5")
        );
        assert_eq!(utc("2025-12-24 10:00:00Z"), is("2025-12-24 10:00:00"));
        assert_eq!(utc("2025-12-24 23:00-01:00"), is("2025-12-25 00:00:00"));
        for text in ["2025-12-24", "2025-12-24 10:00:00", "10:00 +x", "é:+é"] {
            assert_eq!(utc(text), None, "{text}");
        }
    }
}
