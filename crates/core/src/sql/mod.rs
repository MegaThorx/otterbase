//! Understanding the user's SQL without a server: laying it out, finding out
//! what its names refer to, completing it, and filling in its parameters.
//!
//! Everything here is pure and may run on any thread. It works on half-typed
//! text, and positions are always byte ranges into the text that was passed in.

pub mod analysis;
pub mod check;
pub mod comment;
pub mod complete;
pub mod format;
pub mod fuzzy;
pub mod navigate;
#[cfg(test)]
mod noise_tests;
pub mod params;

#[cfg(test)]
mod mysql_tests;
