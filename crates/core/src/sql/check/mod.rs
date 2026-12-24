//! Finds mistakes in SQL while it is being written.
//!
//! A wrong alarm is worse than a missed mistake. So [`check`] only judges what
//! it understands completely: a statement with syntax it doesn't know, and a
//! name that may exist without us knowing, are left alone. [`Known`] says how
//! much is certain, and [`Touched`] what the script itself changes.

mod bind;
mod fixes;
mod fresh;
#[cfg(test)]
mod mysql_tests;
mod parse;
mod syntax;
#[cfg(test)]
mod tests;
mod touched;
mod tree;

use std::{collections::HashSet, ops::Range};

use crate::{ServerInfo, catalog::Catalog, dialect::Dialect};

pub use fixes::closest;
pub use fresh::{names, outdated};
pub use touched::Touched;

/// What the checks have to know about the SQL of a database. All in lower case.
#[derive(Debug, Clone, Copy)]
pub struct Grammar {
    /// The words a statement can start with.
    pub statements: &'static [&'static str],
    /// Columns that every table has and no catalog lists.
    pub hidden_columns: &'static [&'static str],
    /// Functions without parentheses, such as `current_date`.
    pub bare_functions: &'static [&'static str],
    /// Functions that are part of the language, so no catalog lists them.
    pub special_functions: &'static [&'static str],
    /// The database itself finds the mistakes, so only warnings are of use,
    /// and only about statements that are understood.
    pub only_warnings: bool,
    /// The language is that of MySQL or MariaDB, with these rules.
    pub mysql: Option<MySqlRules>,
}

/// What depends on how a server is set up, and which functions there are.
#[derive(Debug, Clone, Copy)]
pub struct MySqlRules {
    /// Tables, schemas, and aliases with another case are others.
    pub exact_tables: bool,
    /// Queries that leave columns out of `group by` are refused.
    pub full_grouping: bool,
    /// Whether a function in lower case comes with any server.
    pub is_built_in: fn(&str) -> bool,
    /// All of these functions.
    pub built_in: fn() -> Vec<&'static str>,
    pub aggregates: &'static [&'static str],
}

/// What names can be looked up in.
#[derive(Clone, Copy)]
pub struct Known<'a> {
    /// `None` leaves out all checks that need one.
    pub catalog: Option<&'a Catalog>,
    /// Where names without a schema are looked for. `None` if nobody asked the
    /// session yet: then only names with a schema can be judged.
    pub search_path: Option<&'a [String]>,
    pub touched: &'a Touched,
    /// `None` if there is no connection.
    pub server: Option<&'a ServerInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub kind: ProblemKind,
    pub range: Range<usize>,
    pub message: String,
    /// The best one first.
    pub fixes: Vec<Fix>,
}

/// Changes that make a problem go away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub title: String,
    /// In the order of the text, without overlaps.
    pub edits: Vec<(Range<usize>, String)>,
    /// Where to go on typing afterwards, in the text as it is then.
    pub cursor: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProblemKind {
    Syntax,
    UnknownSchema,
    UnknownTable,
    UnknownColumn,
    UnknownFunction,
    /// The name before a column isn't one of the tables.
    UnknownAlias,
    AmbiguousColumn,
    DuplicateName,
    /// `insert` with too many or too few values, or a `union` whose parts have
    /// different columns.
    ValueCount,
    Grouping,
    CartesianProduct,
    JoinCondition,
    MissingWhere,
    NullComparison,
    UnusedCte,
}

/// What can be switched off by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Check {
    Syntax,
    Names,
    ValueCount,
    Grouping,
    Joins,
    MissingWhere,
    NullComparison,
    UnusedCte,
}

impl Check {
    pub const ALL: [Self; 8] = [
        Self::Syntax,
        Self::Names,
        Self::ValueCount,
        Self::Grouping,
        Self::Joins,
        Self::MissingWhere,
        Self::NullComparison,
        Self::UnusedCte,
    ];
}

impl ProblemKind {
    pub fn check(self) -> Check {
        match self {
            Self::Syntax => Check::Syntax,
            Self::UnknownSchema
            | Self::UnknownTable
            | Self::UnknownColumn
            | Self::UnknownFunction
            | Self::UnknownAlias
            | Self::AmbiguousColumn
            | Self::DuplicateName => Check::Names,
            Self::ValueCount => Check::ValueCount,
            Self::Grouping => Check::Grouping,
            Self::CartesianProduct | Self::JoinCondition => Check::Joins,
            Self::MissingWhere => Check::MissingWhere,
            Self::NullComparison => Check::NullComparison,
            Self::UnusedCte => Check::UnusedCte,
        }
    }

    /// Whether a catalog that is out of date can be the reason.
    pub fn needs_catalog(self) -> bool {
        !matches!(
            self,
            Self::Syntax
                | Self::CartesianProduct
                | Self::JoinCondition
                | Self::MissingWhere
                | Self::NullComparison
                | Self::UnusedCte
        )
    }

    /// Whether the statement can't run at all. The others are warnings.
    pub fn is_error(self) -> bool {
        !matches!(
            self,
            Self::CartesianProduct
                | Self::JoinCondition
                | Self::MissingWhere
                | Self::NullComparison
                | Self::UnusedCte
        )
    }
}

/// Everything wrong with one statement, in the order of the text. Ranges are
/// relative to `statement`.
pub fn check(
    statement: &str,
    dialect: &dyn Dialect,
    known: &Known,
    off: &HashSet<Check>,
) -> Vec<Problem> {
    let Some(grammar) = dialect.grammar(known.server) else {
        return Vec::new();
    };
    if known.touched.reading() {
        return Vec::new();
    }
    let mut problems = match parse::parse(statement, dialect, grammar) {
        Ok(tree) => bind::check(statement, &tree, dialect, grammar, known),
        Err(_) if grammar.only_warnings => Vec::new(),
        Err(_) => syntax::check(statement, dialect, grammar),
    };
    problems.retain(|problem| {
        !off.contains(&problem.kind.check()) && !(grammar.only_warnings && problem.kind.is_error())
    });
    problems.sort_by_key(|problem| (problem.range.start, problem.range.end));
    problems.dedup();
    problems
}

/// Whether [`check`] understands every part of a statement.
pub fn understands(statement: &str, dialect: &dyn Dialect) -> bool {
    let grammar = dialect.grammar(None);
    grammar.is_some_and(|grammar| parse::parse(statement, dialect, grammar).is_ok())
}
