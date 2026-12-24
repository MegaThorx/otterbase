//! Whether the time of a job has really come. launchd and the Task Scheduler
//! can't be told every time exactly, and start some jobs too often.

use std::time::SystemTime;

use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use otterbase_core::schedule::When;

/// How late a job may start that doesn't make up for anything.
const LATE: SignedDuration = SignedDuration::from_mins(5);

/// `since` is when the system was told these times, `last` when the job
/// started last.
pub fn is_due(
    when: &When,
    catch_up: bool,
    since: SystemTime,
    last: Option<SystemTime>,
    now: &ZonedDateTime,
) -> bool {
    let known = |time: SystemTime| {
        let time = Timestamp::try_from(time).ok()?;
        // Somebody may have set the clock back.
        (time <= now.timestamp()).then_some(time)
    };
    let Ok(late) = now.timestamp().checked_sub(LATE) else {
        return true;
    };
    let start = match catch_up {
        true => known(since).unwrap_or(late),
        false => late,
    };
    let start = start.max(last.and_then(known).unwrap_or(start));
    let next = when.next(&start.to_zoned_datetime(now.time_zone().clone()));
    next.is_some_and(|next| next.timestamp() <= now.timestamp())
}

#[cfg(test)]
mod tests {
    use otterbase_core::schedule::Clock;

    use super::*;

    fn at(text: &str) -> ZonedDateTime {
        format!("{text}[Europe/Berlin]").parse().unwrap()
    }

    fn due(when: &When, catch_up: bool, since: &str, last: Option<&str>, now: &str) -> bool {
        let time = |text| SystemTime::try_from(at(text)).unwrap();
        is_due(when, catch_up, time(since), last.map(time), &at(now))
    }

    #[test]
    fn only_at_its_time() {
        let when = When::Monthly {
            day: 31,
            at: Clock::new(3, 0),
        };
        let long_ago = "2027-01-01T00:00";
        let due = |last, now| due(&when, false, long_ago, last, now);
        assert!(due(None, "2027-02-28T03:00:01"));
        assert!(!due(None, "2027-03-28T03:00:01"));
        assert!(!due(None, "2027-03-30T03:00:01"));
        assert!(due(Some("2027-02-28T03:00:01"), "2027-03-31T03:02"));
        // Once is enough, and later is too late.
        assert!(!due(Some("2027-03-31T03:00:01"), "2027-03-31T03:02"));
        assert!(!due(None, "2027-03-31T09:00"));
    }

    #[test]
    fn makes_up_for_what_was_missed() {
        let when = When::Daily {
            at: Clock::new(3, 0),
        };
        let due = |since, last, now| due(&when, true, since, last, now);
        let before = Some("2027-03-01T03:00:01");
        assert!(due("2027-02-01T00:00", before, "2027-03-04T09:00"));
        assert!(!due("2027-02-01T00:00", before, "2027-03-01T09:00"));
        // Never for a time before it was set up.
        assert!(!due("2027-03-04T08:00", before, "2027-03-04T09:00"));
        assert!(!due("2027-03-04T08:00", None, "2027-03-04T09:00"));
        // A clock that was wrong doesn't stop it for ever.
        let wrong = Some("2031-01-01T00:00");
        assert!(due("2027-02-01T00:00", wrong, "2027-03-04T03:00:01"));
    }
}
