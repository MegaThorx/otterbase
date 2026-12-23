use serde::{Deserialize, Serialize};

use super::{ObjectKind, ObjectRef};

/// A place where an object is used.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Usage {
    /// What uses it.
    pub object: ObjectRef,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Evidence {
    /// The database keeps track of it, and wouldn't let the object go.
    Dependency,
    /// The name stands in the text of a routine, which may mean something
    /// else. Lines count from 1.
    Text { line: usize, text: String },
}

impl ObjectKind {
    /// Whether [`Connection::usages`](crate::Connection::usages) can look for
    /// objects of this kind.
    pub fn has_usages(self) -> bool {
        matches!(
            self,
            Self::Relation(_)
                | Self::Column
                | Self::Routine(_)
                | Self::Sequence
                | Self::Type(_)
                | Self::Extension
                | Self::ForeignServer
        )
    }
}
