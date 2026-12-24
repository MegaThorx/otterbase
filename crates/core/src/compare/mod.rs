//! Compares two databases: what is defined in them, and the rows of their
//! tables.
//!
//! [`SchemaDiff`] finds the differences between two catalogs, lets somebody
//! choose some of them, and writes the script that makes them. [`Loaded`]
//! reads a catalog from a connection, a [`Snapshot`], or a script.

mod copy;
mod dialect;
mod job;
mod loose;
mod rows;
mod schema;
mod scratch;
mod snapshot;
mod value;

pub use copy::*;
pub use dialect::{KnownDefault, MappedType, Role, RowDialect};
pub use job::*;
pub use rows::*;
pub use schema::*;
pub use scratch::{Scratch, Workbench};
pub use snapshot::{Loaded, Snapshot};
pub use value::{Meaning, Shape, Value, fit};

pub use crate::sqlite::value::Affinity;
