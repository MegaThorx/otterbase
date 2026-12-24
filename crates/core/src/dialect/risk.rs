use std::{fmt, ops::Range};

use super::Dialect;

/// How much a statement can break, as far as its text tells. Like
/// [`StatementClass`](super::StatementClass), this is for warnings: a query
/// can still change data through a function it calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Risk {
    /// Changes nothing that outlives the session.
    Reads,
    /// Changes something, or can't be told apart from what does.
    Writes,
    Destroys(Destruction),
}

/// What makes a statement more dangerous than an ordinary change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Destruction {
    UpdateAll,
    DeleteAll,
    Truncate,
    Drop,
    Replace,
}

impl fmt::Display for Destruction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UpdateAll => "UPDATE without WHERE changes every row.",
            Self::DeleteAll => "DELETE without WHERE removes every row.",
            Self::Truncate => "TRUNCATE removes every row.",
            Self::Drop => "DROP removes something for good.",
            Self::Replace => "Restoring replaces everything that is in the database.",
        })
    }
}

/// The statements of `sql` that change something, and where they stand.
pub fn risks(dialect: &dyn Dialect, sql: &str) -> Vec<(Range<usize>, Risk)> {
    dialect
        .split(sql)
        .into_iter()
        .map(|statement| {
            let risk = dialect.risk(&sql[statement.body.clone()]);
            (statement.body, risk)
        })
        .filter(|(_, risk)| *risk != Risk::Reads)
        .collect()
}
