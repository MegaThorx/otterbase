use serde::{Deserialize, Serialize};

use super::RelationKind;

/// The space that a table or materialized view takes up on the server. A
/// partitioned table counts all of its partitions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationSize {
    pub name: String,
    pub kind: RelationKind,
    /// `None` if nobody has counted yet.
    pub estimated_rows: Option<u64>,
    /// In bytes, without the next two.
    pub table: u64,
    /// Long values, if the server keeps them apart from the rows.
    pub toast: Option<u64>,
    pub indexes: u64,
    /// Empty if the server doesn't tell.
    pub index_sizes: Vec<IndexSize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSize {
    pub name: String,
    pub bytes: u64,
}

impl RelationSize {
    pub fn total(&self) -> u64 {
        self.table + self.toast.unwrap_or_default() + self.indexes
    }
}
