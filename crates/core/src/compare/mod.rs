//! Compares two databases: what is defined in them, and the rows of their
//! tables.
//!
//! [`SchemaDiff`] finds the differences between two catalogs, lets somebody
//! choose some of them, and writes the script that makes them.

mod schema;

pub use schema::*;
