//! Round numbers and dates for axes, and how to write them.

use super::Bucket;

const MINUTE: f64 = 60.;
const HOUR: f64 = 3600.;
const DAY: f64 = 86400.;

/// What a number stands for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Plain,
    Percent,
    Bytes,
    /// Bytes in each second.
    BytesPerSecond,
}

impl Unit {
    /// For an axis whose marks are `step` apart.
    pub(super) fn mark(self, value: f64, step: f64) -> String {
        match self {
            Self::Plain => short(value, step),
            Self::Percent => format!("{}%", short(value, step)),
            Self::Bytes => bytes(value),
            Self::BytesPerSecond => format!("{}/s", bytes(value)),
        }
    }

    /// Round numbers around `low..high`, and the distance between them.
    pub(super) fn marks(self, low: f64, high: f64, count: usize) -> (Vec<f64>, f64) {
        if !matches!(self, Self::Bytes | Self::BytesPerSecond) {
            return marks(low, high, count);
        }
        // Round in the unit that is written next to it.
        let mut unit = 1.;
        while unit * 1024. <= low.abs().max(high.abs()) {
            unit *= 1024.;
        }
        let (mut marks, step) = marks(low / unit, high / unit, count);
        marks.iter_mut().for_each(|mark| *mark *= unit);
        (marks, step * unit)
    }

    pub fn exact(self, value: f64) -> String {
        match self {
            Self::Plain => plain(value),
            Self::Percent => format!("{value:.1}%"),
            Self::Bytes => bytes(value),
            Self::BytesPerSecond => format!("{}/s", bytes(value)),
        }
    }
}

pub(super) fn bytes(value: f64) -> String {
    let (mut size, mut ix) = (value.abs(), 0);
    let units = ["B", "kB", "MB", "GB", "TB", "PB"];
    while size >= 1024. && ix + 1 < units.len() {
        size /= 1024.;
        ix += 1;
    }
    let sign = if value < 0. { "-" } else { "" };
    let digits = match size {
        _ if ix == 0 => 0,
        ..10. if size.fract() > 0.05 => 1,
        _ => 0,
    };
    format!("{sign}{size:.digits$} {}", units[ix])
}

fn trim(text: String) -> String {
    match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.').to_owned(),
        false => text,
    }
}

/// `1,234,567.25`
fn plain(value: f64) -> String {
    let size = value.abs();
    if size != 0. && !(1e-4..1e15).contains(&size) {
        return format!("{value:.3e}");
    }
    let digits = match size {
        1e3.. => 2,
        1e0.. => 3,
        _ => 6,
    };
    let text = trim(format!("{size:.digits$}"));
    let (whole, rest) = text.split_once('.').unwrap_or((&text, ""));
    let mut out = String::from(if value < 0. { "-" } else { "" });
    for (ix, digit) in whole.chars().enumerate() {
        if ix > 0 && (whole.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if !rest.is_empty() {
        out.push('.');
        out.push_str(rest);
    }
    out
}

/// `1.5M`, with as many digits as the distance between two marks needs.
fn short(value: f64, step: f64) -> String {
    if value == 0. {
        return "0".into();
    }
    let size = value.abs();
    if !(1e-6..1e15).contains(&size) {
        return format!("{value:.1e}");
    }
    let (divisor, unit) = match size {
        1e12.. => (1e12, "T"),
        1e9.. => (1e9, "B"),
        1e6.. => (1e6, "M"),
        1e4.. => (1e3, "k"),
        _ => (1., ""),
    };
    let digits = (-(step / divisor).abs().log10().floor()).clamp(0., 8.) as usize;
    format!("{}{unit}", trim(format!("{:.digits$}", value / divisor)))
}

/// Round numbers around `low..high`, about `count` of them.
pub(super) fn marks(low: f64, high: f64, count: usize) -> (Vec<f64>, f64) {
    let span = (high - low).max(f64::MIN_POSITIVE);
    let rough = span / count.max(1) as f64;
    let power = 10_f64.powf(rough.log10().floor());
    let step = match rough / power {
        ..1.0001 => power,
        ..2.0001 => 2. * power,
        ..5.0001 => 5. * power,
        _ => 10. * power,
    };
    let first = (low / step).floor() as i64;
    let last = (high / step - 1e-9).ceil() as i64;
    let marks = (first..=last.min(first + 1000)).map(|ix| ix as f64 * step);
    (marks.collect(), step)
}

/// The day a number of days after 1970 stands for.
pub(super) fn date(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let first = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    (year, month as u32, first as u32)
}

pub(super) fn days(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let shifted = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let of_year = (153 * shifted + 2) / 5 + i64::from(day) - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// Reads `2024-05-06 07:08:09.5+02`, with or without the later parts. The
/// time zone is left out: people want to see the time that is in the row.
pub(super) fn parse_time(text: &str) -> Option<f64> {
    let (date, time) = match text.split_once([' ', 'T']) {
        Some((date, time)) => (date, time),
        None => (text, ""),
    };
    let mut parts = date.splitn(3, '-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || time.ends_with("BC") {
        return None;
    }
    let mut seconds = days(year, month, day) as f64 * DAY;
    let time = time.trim_end_matches('Z');
    let time = time.split(['+', '-', ' ']).next().unwrap_or_default();
    for (part, unit) in time.split(':').zip([HOUR, MINUTE, 1.]) {
        if !part.is_empty() {
            seconds += part.parse::<f64>().ok()? * unit;
        }
    }
    Some(seconds)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn month_name(month: u32) -> &'static str {
    MONTHS[(month as usize - 1).min(11)]
}

/// As exact as the value is.
pub(super) fn time_name(at: f64) -> String {
    let day = (at / DAY).floor();
    let (year, month, first) = date(day as i64);
    let rest = at - day * DAY;
    let date = format!("{first} {} {year}", month_name(month));
    if rest == 0. {
        return date;
    }
    let (hour, minute) = ((rest / HOUR) as u32, (rest % HOUR / MINUTE) as u32);
    let second = rest % MINUTE;
    match second {
        0. => format!("{date}, {hour:02}:{minute:02}"),
        _ if second.fract() == 0. => format!("{date}, {hour:02}:{minute:02}:{second:02.0}"),
        _ => format!("{date}, {hour:02}:{minute:02}:{second:06.3}"),
    }
}

/// The start of the stretch a moment is in.
pub(super) fn floor(at: f64, bucket: Bucket) -> f64 {
    let day = (at / DAY).floor() as i64;
    let (year, month, _) = date(day);
    match bucket {
        Bucket::Auto => at,
        Bucket::Minute => (at / MINUTE).floor() * MINUTE,
        Bucket::Hour => (at / HOUR).floor() * HOUR,
        Bucket::Day => day as f64 * DAY,
        // Weeks start on Monday, and 1970 did on a Thursday.
        Bucket::Week => ((day + 3).div_euclid(7) * 7 - 3) as f64 * DAY,
        Bucket::Month => days(year, month, 1) as f64 * DAY,
        Bucket::Year => days(year, 1, 1) as f64 * DAY,
    }
}

pub(super) fn bucket_name(at: f64, bucket: Bucket) -> String {
    let (year, month, _) = date((at / DAY).floor() as i64);
    match bucket {
        Bucket::Month => format!("{} {year}", month_name(month)),
        Bucket::Year => year.to_string(),
        Bucket::Week => format!("week of {}", time_name(at)),
        _ => time_name(at),
    }
}

/// Places for round moments, with their names. The day, or the year, is only
/// written where it changes.
pub(super) fn time_marks(low: f64, high: f64, count: usize) -> Vec<(f64, String)> {
    let rough = ((high - low) / count.max(1) as f64).max(1e-3);
    if rough > 20. * DAY {
        return month_marks(low, high, rough);
    }
    let steps = [
        1.,
        2.,
        5.,
        10.,
        15.,
        30.,
        MINUTE,
        2. * MINUTE,
        5. * MINUTE,
        10. * MINUTE,
        15. * MINUTE,
        30. * MINUTE,
        HOUR,
        2. * HOUR,
        3. * HOUR,
        6. * HOUR,
        12. * HOUR,
        DAY,
        2. * DAY,
        7. * DAY,
        14. * DAY,
        28. * DAY,
    ];
    let step = steps.into_iter().find(|step| *step >= rough);
    let step = step.unwrap_or(28. * DAY);
    let mut marks = Vec::new();
    let mut at = (low / step).ceil() * step;
    let mut last_day = None;
    while at <= high && marks.len() < 1000 {
        let day = (at / DAY).floor();
        let (_, month, first) = date(day as i64);
        let rest = at - day * DAY;
        let is_new = last_day != Some(day);
        let name = if step >= DAY || (rest == 0. && is_new) {
            format!("{first} {}", month_name(month))
        } else if step >= MINUTE {
            format!(
                "{:02}:{:02}",
                (rest / HOUR) as u32,
                (rest % HOUR / MINUTE) as u32
            )
        } else {
            let (hour, minute) = ((rest / HOUR) as u32, (rest % HOUR / MINUTE) as u32);
            format!("{hour:02}:{minute:02}:{:02.0}", rest % MINUTE)
        };
        last_day = Some(day);
        marks.push((at, name));
        at += step;
    }
    marks
}

fn month_marks(low: f64, high: f64, rough: f64) -> Vec<(f64, String)> {
    let months = rough / (30.4 * DAY);
    let step = [1, 2, 3, 6, 12, 24, 60, 120, 240, 600, 1200]
        .into_iter()
        .find(|step| f64::from(*step) >= months)
        .unwrap_or(12_000);
    let (year, month, _) = date((low / DAY).floor() as i64);
    let step = i64::from(step);
    let mut at = (year * 12 + i64::from(month) - 1).div_euclid(step) * step;
    let mut marks = Vec::new();
    while marks.len() < 1000 {
        let (year, month) = (at.div_euclid(12), at.rem_euclid(12) as u32 + 1);
        let seconds = days(year, month, 1) as f64 * DAY;
        if seconds > high {
            break;
        }
        if seconds >= low {
            let name = match (step >= 12, month) {
                (true, _) | (_, 1) => year.to_string(),
                _ => month_name(month).to_owned(),
            };
            marks.push((seconds, name));
        }
        at += step;
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_readable() {
        assert_eq!(Unit::Plain.exact(1234567.25), "1,234,567.25");
        assert_eq!(Unit::Plain.exact(-0.125), "-0.125");
        assert_eq!(Unit::Plain.exact(1e20), "1.000e20");
        assert_eq!(Unit::Plain.mark(1_500_000., 500_000.), "1.5M");
        assert_eq!(Unit::Plain.mark(2_000_000., 500_000.), "2M");
        assert_eq!(Unit::Plain.mark(0.25, 0.05), "0.25");
        assert_eq!(Unit::Plain.mark(2500., 500.), "2500");
        assert_eq!(Unit::Bytes.mark(1536., 512.), "1.5 kB");
        assert_eq!(Unit::BytesPerSecond.mark(0., 512.), "0 B/s");
        assert_eq!(Unit::Percent.exact(99.95), "100.0%");
    }

    #[test]
    fn marks_are_round() {
        assert_eq!(marks(0., 97., 5), (vec![0., 20., 40., 60., 80., 100.], 20.));
        assert_eq!(marks(-3., 3., 3).0, [-4., -2., 0., 2., 4.]);
        assert_eq!(marks(0., 100., 5).0.last(), Some(&100.));
        let (marks, step) = Unit::Bytes.marks(0., 3.5 * 1024. * 1024., 4);
        let names: Vec<_> = marks.iter().map(|at| Unit::Bytes.mark(*at, step)).collect();
        assert_eq!(names, ["0 B", "1 MB", "2 MB", "3 MB", "4 MB"]);
    }

    #[test]
    fn dates_in_both_directions() {
        for day in [-800_000, -1, 0, 59, 11_016, 19_782, 2_900_000] {
            let (year, month, first) = date(day);
            assert_eq!(days(year, month, first), day);
        }
        assert_eq!(date(19_782), (2024, 2, 29));
        assert_eq!(parse_time("1970-01-02 01:02:03.5+02"), Some(90_123.5));
        assert_eq!(parse_time("2024-02-29T00:00:00Z"), Some(19_782. * DAY));
        for none in ["infinity", "12:00", "", "2024-13-01", "0044-03-15 BC"] {
            assert_eq!(parse_time(none), None, "{none}");
        }
        assert_eq!(
            time_name(parse_time("2024-05-06 07:08:09").unwrap()),
            "6 May 2024, 07:08:09"
        );
        assert_eq!(time_name(19_782. * DAY), "29 Feb 2024");
    }

    #[test]
    fn stretches_of_time() {
        let at = parse_time("2024-05-08 07:08:09").unwrap();
        let name = |bucket| bucket_name(floor(at, bucket), bucket);
        assert_eq!(name(Bucket::Week), "week of 6 May 2024");
        assert_eq!(name(Bucket::Month), "May 2024");
        assert_eq!(name(Bucket::Year), "2024");
        assert_eq!(name(Bucket::Hour), "8 May 2024, 07:00");
    }

    #[test]
    fn time_marks_say_what_changed() {
        let names = |from: &str, to: &str| -> Vec<String> {
            let marks = time_marks(parse_time(from).unwrap(), parse_time(to).unwrap(), 5);
            marks.into_iter().map(|(_, name)| name).collect()
        };
        assert_eq!(
            names("2024-01-01 18:00", "2024-01-02 09:00"),
            ["18:00", "21:00", "2 Jan", "03:00", "06:00", "09:00"]
        );
        assert_eq!(
            names("2023-10-05", "2024-03-05"),
            ["Nov", "Dec", "2024", "Feb", "Mar"]
        );
        assert_eq!(
            names("2001-01-01", "2020-01-01"),
            ["2005", "2010", "2015", "2020"]
        );
    }
}
