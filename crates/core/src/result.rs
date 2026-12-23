use std::{ops::Range, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{QueryError, RowBatch, catalog::ObjectName};

/// What a running query reports, in order.
#[derive(Debug)]
pub enum QueryEvent {
    /// A new result set starts.
    Columns(Vec<ColumnInfo>),
    /// More rows of the current result set.
    Rows(RowBatch),
    /// The requested number of rows has arrived and the server has more.
    /// Nothing else follows until [`Query::fetch_more`], [`Query::finish`], or
    /// [`Query::cancel`]. Only the last statement of a query pauses. Those
    /// before it are cut off, so that the next one can start.
    ///
    /// [`Query::fetch_more`]: crate::Query::fetch_more
    /// [`Query::finish`]: crate::Query::finish
    /// [`Query::cancel`]: crate::Query::cancel
    Paused,
    /// The server said something that isn't an error, such as `RAISE NOTICE`.
    Notice(Notice),
    StatementDone(StatementSummary),
    /// The query failed or was cancelled. Always the last event.
    Failed(QueryError),
    /// Every statement finished. Always the last event. The time leaves out
    /// pauses, when the server was waiting for us.
    Finished {
        elapsed: Duration,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSummary {
    /// Where the statement stands in the SQL that was submitted, in bytes.
    pub range: Range<usize>,
    /// Rows returned or changed.
    pub rows: u64,
    /// The rows that arrived, if the statement had more that were left out.
    /// `rows` then counts all of them, if the server got that far.
    pub cut_off: Option<u64>,
    /// What the server says it did, such as `CREATE TABLE`, if it says so.
    pub tag: Option<String>,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub severity: String,
    pub message: String,
}

/// One column of a result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ColumnInfo {
    pub name: String,
    /// The server's number for the type, 0 if unknown.
    pub type_id: u32,
    /// As it would be written in SQL. Empty for a type that isn't built in
    /// until [`Connection::resolve_columns`](crate::Connection::resolve_columns)
    /// has looked it up.
    pub type_name: String,
    pub category: TypeCategory,
    /// The table column the values come from, unless they were computed.
    pub source: Option<ColumnSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSource {
    /// Matches [`Relation::id`](crate::catalog::Relation::id).
    pub table_id: u32,
    /// Matches [`Column::number`](crate::catalog::Column::number).
    pub column_number: i16,
    /// Names, filled in by
    /// [`Connection::resolve_columns`](crate::Connection::resolve_columns).
    pub table: Option<ObjectName>,
    pub column: Option<String>,
}

/// What kind of values a type holds, for alignment, viewers, and editors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TypeCategory {
    Number,
    Text,
    Boolean,
    DateTime,
    Interval,
    Json,
    Xml,
    Binary,
    Uuid,
    Array,
    Range,
    Enum,
    Composite,
    Geometry,
    Network,
    #[default]
    Other,
}
