//! Compares two databases: what is defined in them, and the rows of their
//! tables.
//!
//! [`SchemaDiff`] finds the differences between two catalogs, lets somebody
//! choose some of them, and writes the script that makes them. [`Loaded`]
//! reads a catalog from a connection, a [`Snapshot`], or a script.

mod schema;
mod scratch;
mod snapshot;

pub use schema::*;
pub use scratch::Scratch;
pub use snapshot::{Loaded, Snapshot};
