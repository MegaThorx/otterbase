//! The MySQL driver, against real servers. See docs/DEVELOPMENT.md for how to
//! start them. Every test runs against each server whose variable is set, and
//! is skipped, loudly, if there is none.
#[path = "../common/mod.rs"]
mod common;

mod alter;
mod backup;
mod catalog;
mod checking;
mod chosen;
#[cfg(unix)]
mod client;
mod data;
mod ddl;
mod encryption;
mod examining;
mod random;
mod read_only;
mod renaming;
mod runs;
mod saving;
mod server;
mod transfer;
mod usages;
mod values;
mod watching;

use server::{Server, cell, done, each, series, until_paused};
