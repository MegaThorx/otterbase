//! Jobs that run by themselves: when, what, and what becomes of their files.
//!
//! All of it is plain data and pure decisions. Who starts them at the right
//! moment is up to the system, and the app tells it.

mod files;
mod plan;
mod when;

pub use files::{Written, checksum, is_unchanged, remove, written};
pub use plan::{
    Attach, KEEP_MAX, MailRule, MailWhen, Mark, Plan, Step, TOKENS, fill_name, fingerprint,
};
pub use when::{Clock, CronDays, DAYS, Days, Times, When, week_day};
