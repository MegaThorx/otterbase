use std::time::{Duration, SystemTime};

use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

fn local(time: SystemTime) -> Option<ZonedDateTime> {
    let time = Timestamp::try_from(time).ok()?;
    Some(time.to_zoned_datetime(TimeZone::system()))
}

/// `14:03:22`
pub fn clock(time: SystemTime) -> String {
    local(time).map_or_else(String::new, |time| time.strftime("%H:%M:%S").to_string())
}

/// `2026-12-24`, for the names of files.
pub fn today() -> String {
    local(SystemTime::now()).map_or_else(String::new, |time| time.date().to_string())
}

/// `14:03:22` if it was today, `22 Dec, 14:03` or `22 Dec 2025, 14:03` if not.
pub fn moment(time: SystemTime) -> String {
    let (Some(time), Some(now)) = (local(time), local(SystemTime::now())) else {
        return String::new();
    };
    let format = match () {
        () if time.date() == now.date() => "%H:%M:%S",
        () if time.year() == now.year() => "%-d %b, %H:%M",
        () => "%-d %b %Y, %H:%M",
    };
    time.strftime(format).to_string()
}

/// `Thursday, 24 December 2026, 14:03`, for text that is read elsewhere.
pub fn full_moment(time: SystemTime) -> String {
    let format = "%A, %-d %B %Y, %H:%M";
    local(time).map_or_else(String::new, |time| time.strftime(format).to_string())
}

/// `0.4 ms`, `12 ms`, `1.25 s`, `3 min 5 s`
pub fn duration(time: Duration) -> String {
    let ms = time.as_secs_f64() * 1000.;
    match ms {
        ..9.95 => format!("{ms:.1} ms"),
        ..999.5 => format!("{ms:.0} ms"),
        ..60_000. => format!("{:.2} s", ms / 1000.),
        _ => {
            let seconds = time.as_secs();
            format!("{} min {} s", seconds / 60, seconds % 60)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_short() {
        let text = |us| duration(Duration::from_micros(us));
        assert_eq!(text(0), "0.0 ms");
        assert_eq!(text(9_960), "10 ms");
        assert_eq!(text(1_250_000), "1.25 s");
        assert_eq!(text(185_000_000), "3 min 5 s");
    }

    #[test]
    fn old_moments_have_a_date() {
        assert!(moment(SystemTime::UNIX_EPOCH).contains("19"));
        assert_eq!(moment(SystemTime::now()).len(), 8);
    }
}
