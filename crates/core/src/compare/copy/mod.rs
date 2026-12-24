//! Copies tables from one database to another, which can be of another kind.
//!
//! [`CopyTables::plan`] works out what the new tables look like, and lists all
//! that can't be carried over. [`CopyPlan::run`] makes them and sends the rows,
//! without files in between. Each value is checked before it is sent, as some
//! servers round or cut what doesn't fit without a word.

mod plan;
mod run;

use serde::{Deserialize, Serialize};

use crate::catalog::ObjectName;

pub use plan::{CopyPlan, PlannedColumn, PlannedTable};
pub use run::Copied;

/// Tables to copy, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyTables {
    pub tables: Vec<CopyTable>,
    #[serde(default)]
    pub if_there: IfThere,
    #[serde(default)]
    pub on_misfit: OnMisfit,
    /// Indexes that aren't unique. Those that are belong to the table.
    #[serde(default = "yes")]
    pub indexes: bool,
    #[serde(default = "yes")]
    pub foreign_keys: bool,
    #[serde(default = "yes")]
    pub comments: bool,
    /// Compares all rows again afterwards.
    #[serde(default = "yes")]
    pub verify: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyTable {
    pub from: ObjectName,
    pub to: ObjectName,
    /// The types that somebody chose, by the name of the column.
    #[serde(default)]
    pub types: Vec<(String, String)>,
    /// Columns that aren't copied.
    #[serde(default)]
    pub without: Vec<String>,
}

/// What to do with a table that is there already.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IfThere {
    #[default]
    Fail,
    /// Adds the rows to its own.
    Append,
    /// Deletes its rows first, but keeps the table as it is.
    Empty,
    /// Drops it, and makes it anew.
    Replace,
}

/// What to do with a row that has a value the new table can't hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnMisfit {
    /// Copies nothing at all.
    #[default]
    Fail,
    /// Leaves the row out, and says so.
    LeaveOut,
}

impl CopyTable {
    pub fn new(from: ObjectName, to: ObjectName) -> Self {
        Self {
            from,
            to,
            types: Vec::new(),
            without: Vec::new(),
        }
    }
}

impl CopyTables {
    pub fn new(tables: Vec<CopyTable>) -> Self {
        Self {
            tables,
            if_there: IfThere::default(),
            on_misfit: OnMisfit::default(),
            indexes: true,
            foreign_keys: true,
            comments: true,
            verify: true,
        }
    }

    /// What is wrong with it before anybody asks a server.
    pub fn problem(&self) -> Option<String> {
        if self.tables.is_empty() {
            return Some("Choose at least one table.".into());
        }
        let mut names: Vec<_> = self.tables.iter().map(|table| &table.to).collect();
        names.sort();
        let twice = names.windows(2).find(|pair| pair[0] == pair[1])?;
        Some(format!("Two tables would be called {}.", twice[0]))
    }
}
