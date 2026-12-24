//! Jobs that run by themselves, without the window. The page for them is in
//! `features/schedule`.
//!
//! The system starts `otterbase schedule run ID` at the right moment. All that
//! it knows is that number: what to do is in the store, together with what the
//! user agreed to, so nothing runs that isn't as it was then.

mod run;
#[allow(dead_code)]
pub mod system;
mod work;

pub use run::{Runner, code, lock_folder};
pub use work::{Need, Work};

use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use otterbase_core::{mail::MailServer, schedule::Plan};
use serde::Deserialize;
use serde_json::Value;

/// The key of the setting with the mail server.
pub const MAIL_SERVER: &str = "mail.server";
/// The key of the setting with the most megabytes that a mail may carry.
pub const MAIL_LIMIT: &str = "mail.limit";
pub const MAIL_LIMIT_DEFAULT: u32 = 10;

/// How mail is sent, as the settings have it.
#[derive(Debug, Clone, Default)]
pub struct MailSettings {
    /// `None` if the user never set one up. Then nothing is ever sent.
    pub server: Option<MailServer>,
    pub limit_mb: u32,
}

impl MailSettings {
    pub fn read(values: &BTreeMap<String, Value>) -> Self {
        fn get<T: for<'a> Deserialize<'a>>(value: Option<&Value>) -> Option<T> {
            serde_json::from_value(value?.clone()).ok()
        }
        Self {
            server: get(values.get(MAIL_SERVER)),
            limit_mb: get(values.get(MAIL_LIMIT)).unwrap_or(MAIL_LIMIT_DEFAULT),
        }
    }
}

/// The next time a plan runs, as far as it can be told without the system.
pub fn next_run(plan: &Plan) -> Option<SystemTime> {
    let now = jiff::ZonedDateTime::now();
    let next = plan.when.next(&now)?.timestamp().as_millisecond();
    let next = Duration::from_millis(next.try_into().ok()?);
    Some(UNIX_EPOCH + next)
}
