//! The MySQL driver, against real servers. See docs/DEVELOPMENT.md for how to
//! start them. Every test runs against each server whose variable is set, and
//! is skipped, loudly, if there is none.
#[path = "../common/mod.rs"]
mod common;

mod backup;
mod catalog;
mod data;
mod ddl;
mod encryption;
mod read_only;
mod runs;
mod server;
mod transfer;
mod usages;
mod values;
mod watching;

use server::{Server, cell, done, each, series, until_paused};
