//! When a job runs, and which moment is next.

use std::{collections::BTreeMap, fmt};

use jiff::{
    ZonedDateTime,
    civil::{Date, Weekday},
};
use serde::{Deserialize, Serialize};

const MINUTES_A_DAY: u32 = 24 * 60;
/// Cron can name a day that comes only once in many years, such as a 29th of
/// February that is a Monday.
const MAX_DAYS: usize = 366 * 29;

/// A time on the clock, in the time zone of the computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Clock {
    pub hour: u8,
    pub minute: u8,
}

impl Clock {
    pub const fn new(hour: u8, minute: u8) -> Self {
        Self { hour, minute }
    }

    /// Reads `3:00` or `03:00`.
    pub fn parse(text: &str) -> Option<Self> {
        let (hour, minute) = text.trim().split_once(':')?;
        let is_number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !is_number(hour) || !is_number(minute) || minute.len() != 2 {
            return None;
        }
        let clock = Self::new(hour.parse().ok()?, minute.parse().ok()?);
        (clock.hour < 24 && clock.minute < 60).then_some(clock)
    }
}

impl fmt::Display for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

impl From<Clock> for String {
    fn from(clock: Clock) -> Self {
        clock.to_string()
    }
}

impl TryFrom<String> for Clock {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text).ok_or_else(|| format!("“{text}” isn't a time"))
    }
}

/// How often a job runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// Every so many minutes, counted from midnight each day.
    Minutes(u32),
    Daily {
        at: Clock,
    },
    Weekly {
        /// 0 is Monday.
        days: Vec<u8>,
        at: Clock,
    },
    Monthly {
        /// From 1 to 31. In a month that is shorter, the last day counts.
        day: u8,
        at: Clock,
    },
    /// The five fields of cron.
    Cron(String),
}

pub const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// The moments that a [`When`] stands for, in a form that every system's
/// scheduler can be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Times {
    pub days: Days,
    /// In order, each once.
    pub at: Vec<Clock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Days {
    Every,
    /// From Monday on.
    Week([bool; 7]),
    /// The last day, if the month has fewer.
    Month(u8),
    Cron(CronDays),
}

/// The three last fields of cron. `None` stands for any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronDays {
    pub month_days: Option<Vec<u8>>,
    pub months: Option<Vec<u8>>,
    /// 0 is Monday. If both kinds of days are named, one of them is enough.
    pub week_days: Option<Vec<u8>>,
}

impl Days {
    fn has(&self, date: Date) -> bool {
        let day = date.day() as u8;
        let week_day = date.weekday().to_monday_zero_offset() as usize;
        match self {
            Self::Every => true,
            Self::Week(days) => days[week_day],
            Self::Month(wanted) => day == (*wanted).min(date.days_in_month() as u8),
            Self::Cron(cron) => {
                let in_month = cron
                    .months
                    .as_ref()
                    .is_none_or(|months| months.contains(&(date.month() as u8)));
                let by_month = cron.month_days.as_ref().map(|days| days.contains(&day));
                let by_week = cron.week_days.as_ref();
                let by_week = by_week.map(|days| days.contains(&(week_day as u8)));
                in_month
                    && match (by_month, by_week) {
                        (None, None) => true,
                        (Some(fits), None) | (None, Some(fits)) => fits,
                        (Some(a), Some(b)) => a || b,
                    }
            }
        }
    }
}

impl Times {
    /// The first moment after `now`, in its time zone. A time that the change
    /// to summer time leaves out is left out here, too, and one that comes
    /// twice counts once.
    pub fn next(&self, now: &ZonedDateTime) -> Option<ZonedDateTime> {
        let mut date = now.date();
        for _ in 0..MAX_DAYS {
            if self.days.has(date) {
                for clock in &self.at {
                    let wanted = date.at(clock.hour as i8, clock.minute as i8, 0, 0);
                    let Ok(moment) = wanted.to_zoned_datetime(now.time_zone().clone()) else {
                        continue;
                    };
                    if moment.datetime() == wanted && moment.timestamp() > now.timestamp() {
                        return Some(moment);
                    }
                }
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    /// The same times with the hours put together that share their minutes:
    /// the minutes, and in which hours they count.
    pub fn grouped(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut hours: BTreeMap<u8, Vec<u8>> = BTreeMap::new();
        for clock in &self.at {
            hours.entry(clock.hour).or_default().push(clock.minute);
        }
        let mut groups: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for (hour, minutes) in hours {
            match groups.iter_mut().find(|(known, _)| *known == minutes) {
                Some((_, hours)) => hours.push(hour),
                None => groups.push((minutes, vec![hour])),
            }
        }
        groups
    }
}

impl When {
    /// What is wrong with it, or the times it stands for.
    pub fn times(&self) -> Result<Times, String> {
        let once = |days, at: &Clock| {
            Ok(Times {
                days,
                at: vec![*at],
            })
        };
        match self {
            Self::Minutes(every) => {
                if !(1..=MINUTES_A_DAY).contains(every) {
                    return Err("Choose from 1 to 1440 minutes.".into());
                }
                let minutes = (0..MINUTES_A_DAY).step_by(*every as usize);
                let clock = |minute| Clock::new((minute / 60) as u8, (minute % 60) as u8);
                Ok(Times {
                    days: Days::Every,
                    at: minutes.map(clock).collect(),
                })
            }
            Self::Daily { at } => once(Days::Every, at),
            Self::Weekly { days, at } => {
                let mut week = [false; 7];
                for day in days {
                    *week.get_mut(*day as usize).ok_or("A week has 7 days.")? = true;
                }
                match week.contains(&true) {
                    true => once(Days::Week(week), at),
                    false => Err("Choose at least one day.".into()),
                }
            }
            Self::Monthly { day, at } => match day {
                1..=31 => once(Days::Month(*day), at),
                _ => Err("Choose a day from 1 to 31.".into()),
            },
            Self::Cron(text) => cron(text),
        }
    }

    pub fn next(&self, now: &ZonedDateTime) -> Option<ZonedDateTime> {
        self.times().ok()?.next(now)
    }

    /// In words, such as `Every day at 03:00`.
    pub fn describe(&self) -> String {
        match self {
            Self::Minutes(1) => "Every minute".into(),
            Self::Minutes(60) => "Every hour".into(),
            Self::Minutes(1440) => "Every day at 00:00".into(),
            Self::Minutes(every) if every % 60 == 0 => format!("Every {} hours", every / 60),
            Self::Minutes(every) => format!("Every {every} minutes"),
            Self::Daily { at } => format!("Every day at {at}"),
            Self::Weekly { days, at } => {
                let mut days = days.clone();
                days.sort_unstable();
                days.dedup();
                match days[..] {
                    [0, 1, 2, 3, 4] => format!("Monday to Friday at {at}"),
                    [0, 1, 2, 3, 4, 5, 6] => format!("Every day at {at}"),
                    _ => {
                        let names = days.iter().filter_map(|day| DAYS.get(*day as usize));
                        let names: Vec<_> = names.copied().collect();
                        format!("{} at {at}", names.join(", "))
                    }
                }
            }
            Self::Monthly { day: 31, at } => format!("Last day of the month at {at}"),
            Self::Monthly { day, at } => format!("Day {day} of the month at {at}"),
            Self::Cron(text) => {
                let fields: Vec<_> = text.split_whitespace().collect();
                format!("Cron {}", fields.join(" "))
            }
        }
    }
}

/// Reads `minute hour day month weekday`.
fn cron(text: &str) -> Result<Times, String> {
    let fields: Vec<_> = text.split_whitespace().collect();
    let [minute, hour, day, month, week_day] = fields[..] else {
        return Err("Write five fields: minute, hour, day, month, and day of the week.".into());
    };
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    const WEEK: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    let minutes = field(minute, "minute", 0, 59, &[])?;
    let hours = field(hour, "hour", 0, 23, &[])?;
    let month_days = field(day, "day", 1, 31, &[])?;
    let months = field(month, "month", 1, 12, &MONTHS)?;
    let week_days = field(week_day, "day of the week", 0, 7, &WEEK)?.map(|days| {
        // Here, both 0 and 7 are Sunday.
        let mut days: Vec<_> = days.iter().map(|day| (day + 6) % 7).collect();
        days.sort_unstable();
        days.dedup();
        days
    });
    let all = |values: Option<Vec<u8>>, end| values.unwrap_or_else(|| (0..end).collect());
    let minutes = all(minutes, 60);
    let at = all(hours, 24).into_iter().flat_map(|hour| {
        let minutes = minutes.iter();
        minutes.map(move |minute| Clock::new(hour, *minute))
    });
    let times = Times {
        at: at.collect(),
        days: match (&month_days, &months, &week_days) {
            (None, None, None) => Days::Every,
            _ => Days::Cron(CronDays {
                month_days,
                months,
                week_days,
            }),
        },
    };
    // Such as the 31st of February.
    let start = jiff::civil::date(2024, 1, 1).to_zoned_datetime(jiff::tz::TimeZone::UTC);
    match start.is_ok_and(|start| times.next(&start).is_some()) {
        true => Ok(times),
        false => Err("There is no such day.".into()),
    }
}

/// `*`, `5`, `1-5`, `*/10`, `0-30/10`, and several of them with commas. `None`
/// is any value.
fn field(
    text: &str,
    name: &str,
    min: u8,
    max: u8,
    names: &[&str],
) -> Result<Option<Vec<u8>>, String> {
    let wrong = || format!("“{text}” isn't a valid {name}. Use numbers from {min} to {max}.");
    if text == "*" {
        return Ok(None);
    }
    let number = |text: &str| -> Result<u8, String> {
        let lower = text.to_ascii_lowercase();
        if let Some(place) = names.iter().position(|name| *name == lower) {
            return Ok(place as u8 + u8::from(names.len() == 12));
        }
        let is_number = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let value = is_number.then(|| text.parse::<u8>().ok()).flatten();
        value
            .filter(|value| (min..=max).contains(value))
            .ok_or_else(wrong)
    };
    let mut found = Vec::new();
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step = step.parse::<u8>().ok().filter(|step| *step > 0);
                (range, step.ok_or_else(wrong)?)
            }
            None => (part, 1),
        };
        let (first, last) = match range.split_once('-') {
            _ if range == "*" => (min, max),
            Some((first, last)) => (number(first)?, number(last)?),
            // `5/10` starts there and has no end.
            None if part.contains('/') => (number(range)?, max),
            None => (number(range)?, number(range)?),
        };
        if first > last {
            return Err(wrong());
        }
        found.extend((first..=last).step_by(step as usize));
    }
    found.sort_unstable();
    found.dedup();
    Ok(Some(found))
}

/// The number that [`When::Weekly`] uses.
pub fn week_day(day: Weekday) -> u8 {
    day.to_monday_zero_offset() as u8
}

#[cfg(test)]
mod tests {
    use jiff::tz::TimeZone;

    use super::*;

    fn next(when: &When, now: &str, count: usize) -> Vec<String> {
        let zone = TimeZone::get("Europe/Berlin").unwrap();
        let now: jiff::civil::DateTime = now.parse().unwrap();
        let mut now = now.to_zoned_datetime(zone).unwrap();
        (0..count)
            .map(|_| {
                now = when.next(&now).unwrap();
                now.strftime("%Y-%m-%d %H:%M").to_string()
            })
            .collect()
    }

    #[test]
    fn finds_the_next_moment() {
        let at = Clock::new(3, 0);
        let daily = When::Daily { at };
        assert_eq!(
            next(&daily, "2026-12-31 03:00", 2),
            ["2027-01-01 03:00", "2027-01-02 03:00"]
        );
        let weekly = When::Weekly {
            days: vec![4, 0],
            at,
        };
        assert_eq!(
            next(&weekly, "2026-12-24 12:00", 3),
            ["2026-12-25 03:00", "2026-12-28 03:00", "2027-01-01 03:00"]
        );
        // Counted anew from midnight.
        assert_eq!(
            next(&When::Minutes(45), "2026-12-24 22:31", 3),
            ["2026-12-24 23:15", "2026-12-25 00:00", "2026-12-25 00:45"]
        );
    }

    #[test]
    fn short_months_use_their_last_day() {
        let monthly = |day| When::Monthly {
            day,
            at: Clock::new(1, 0),
        };
        assert_eq!(
            next(&monthly(30), "2027-01-30 12:00", 3),
            ["2027-02-28 01:00", "2027-03-30 01:00", "2027-04-30 01:00"]
        );
        assert_eq!(
            next(&monthly(29), "2028-02-01 12:00", 1),
            ["2028-02-29 01:00"]
        );
        assert_eq!(
            next(&monthly(31), "2027-04-01 12:00", 1),
            ["2027-04-30 01:00"]
        );
    }

    #[test]
    fn summer_time() {
        let at = Clock::new(2, 30);
        let daily = When::Daily { at };
        assert_eq!(next(&daily, "2026-03-28 12:00", 1), ["2026-03-30 02:30"]);
        assert_eq!(
            next(&daily, "2026-10-24 12:00", 2),
            ["2026-10-25 02:30", "2026-10-26 02:30"]
        );
    }

    #[test]
    fn reads_cron() {
        let cron = |text: &str| When::Cron(text.into());
        assert_eq!(
            next(&cron("*/20 9-17 * * mon-fri"), "2026-12-25 17:20", 2),
            ["2026-12-25 17:40", "2026-12-28 09:00"]
        );
        // Either of the two kinds of days.
        assert_eq!(
            next(&cron("0 0 13 * 5"), "2026-12-01 00:00", 3),
            ["2026-12-04 00:00", "2026-12-11 00:00", "2026-12-13 00:00"]
        );
        assert_eq!(
            next(&cron("0 0 * * 7"), "2026-12-24 00:00", 1),
            ["2026-12-27 00:00"]
        );
        assert_eq!(
            next(&cron("0 0 29 2 *"), "2026-12-24 00:00", 1),
            ["2028-02-29 00:00"]
        );
        for wrong in [
            "",
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "*/0 * * * *",
            "5-1 * * * *",
            "0 0 31 2 *",
            "a * * * *",
            "* * * foo *",
            "+1 * * * *",
        ] {
            assert!(cron(wrong).times().is_err(), "{wrong}");
        }
    }

    #[test]
    fn hours_that_are_alike_go_together() {
        let times = When::Minutes(30).times().unwrap();
        assert_eq!(times.grouped(), [(vec![0, 30], (0..24).collect())]);
        let times = When::Minutes(90).times().unwrap();
        assert_eq!(times.grouped().len(), 2);
    }

    #[test]
    fn words() {
        let at = Clock::new(3, 5);
        let days = vec![0, 1, 2, 3, 4];
        assert_eq!(
            When::Weekly { days, at }.describe(),
            "Monday to Friday at 03:05"
        );
        assert_eq!(When::Minutes(120).describe(), "Every 2 hours");
        assert_eq!(Clock::parse("3:05"), Some(at));
        for wrong in ["", "3", "24:00", "3:5", "3:60", "+3:00", "-1:00"] {
            assert_eq!(Clock::parse(wrong), None, "{wrong}");
        }
    }
}
