//! Rows as values, as text, and as SQL.
//!
//! Whatever exports, imports, edits, or compares rows builds on these parts.
//! Values are always the server's own text, with `None` for NULL, so nothing
//! is lost on the way.
//!
//! - [`RowWriter`] writes rows as CSV, JSON, Markdown, `INSERT`, and more.
//! - [`TableQuery`] and [`Filter`] build the queries that show a table.
//! - [`EditTarget`] says whether and how single rows can be changed, and
//!   [`save`] changes them, all or none.
//! - [`json`], [`parse_array`], and [`delimited`] read text with a structure.
//! - [`Summarizer`], [`SortKey`], and [`group_rows`] work on loaded rows.

mod aggregate;
mod array;
mod compare;
mod decimal;
pub mod delimited;
mod filter;
mod group;
pub mod json;
mod save;
mod select;
mod table;
mod write;
mod zone;

pub use aggregate::{Summarizer, Summary};
pub use array::{ArrayText, ArrayValue, parse_array, write_array};
pub use compare::SortKey;
pub(crate) use compare::instant;
pub use decimal::{Decimal, NotDecimal};
pub use filter::{Condition, Filter, Operator, check_condition};
pub use group::{Aggregate, Function, Grouping, group_rows};
pub use save::{Conflict, ConflictKind, SaveError, SavedRow, save, text_settings};
pub use select::{Sort, TableColumn, TableQuery};
pub use table::{
    Change, EditTarget, Known, Locator, NewValue, Reference, TableDetails, reads_table_once,
};
pub use write::{Format, OutputColumn, RowWriter, SqlTarget};
pub(crate) use zone::{split_offset, to_utc};
