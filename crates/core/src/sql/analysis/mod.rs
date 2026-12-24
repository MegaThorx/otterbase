//! What the names in a statement stand for, as far as its text tells.
//!
//! [`analyze`] reads one statement and never fails. Half-typed SQL gives
//! whatever could be understood, so completion, error checks, going to a
//! definition, and renaming can all build on the same result:
//!
//! - [`Scope`]: a query or subquery with its tables ([`Source`]), its `with`
//!   queries ([`Cte`]), its clauses, and the columns it returns.
//! - [`Reference`]: each use of a table, column, function, or type.
//! - [`Name`]: every name knows its byte range in the text that was passed in,
//!   also where it is declared, as with an alias.
//!
//! ```
//! use otterbase_core::{driver, sql::analysis::{ReferenceKind, analyze}};
//! let dialect = driver::by_id("postgres").unwrap().dialect();
//! let sql = "select o.id from orders o where exists (select 1 from items where order_id = o.id)";
//! let analysis = analyze(sql, 0..sql.len(), dialect);
//! // The table behind the second `o`, seen from inside the subquery.
//! let name = analysis.reference_at(sql.rfind("o.id").unwrap()).unwrap();
//! assert_eq!(name.kind, ReferenceKind::Column);
//! let source = analysis.source(name.scope, "o").unwrap();
//! assert_eq!(&sql[source.range.clone()], "orders o");
//! ```
//!
//! Nothing here knows what exists in the database. [`Resolver`] adds that: it
//! looks names up in a [`Catalog`](crate::catalog::Catalog).

mod parser;
mod resolve;
#[cfg(test)]
mod tests;

use std::ops::Range;

pub use parser::analyze;
pub(super) use parser::unquote;
pub(super) use resolve::matches_path;
pub use resolve::{Origin, ResolvedColumn, Resolver, Table};

/// The parts of one statement. Ranges are in bytes of the whole text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Analysis {
    /// The statement itself is the first; a scope comes after its parent.
    pub scopes: Vec<Scope>,
    /// In the order of the text.
    pub references: Vec<Reference>,
    /// See [`Dialect::ignores_case`](crate::Dialect::ignores_case).
    pub ignores_case: bool,
}

/// An index into [`Analysis::scopes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeId(pub usize);

/// A query, a statement that changes rows, or anything else that has names of
/// its own.
#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    pub parent: Option<ScopeId>,
    /// Without the parentheses around it.
    pub range: Range<usize>,
    pub kind: ScopeKind,
    /// Whether it can use the tables of its parent. A subquery in `from`
    /// can't unless it is `lateral`, but still those further out.
    pub correlated: bool,
    /// Can be used in here and in everything inside.
    pub ctes: Vec<Cte>,
    /// The tables whose columns can be used, in their order. For a statement
    /// that changes rows, its table comes first.
    pub sources: Vec<Source>,
    /// What a `select` or `returning` gives back.
    pub output: Vec<OutputColumn>,
    pub clauses: Vec<ClauseSpan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    /// Only holds `with` queries for the statement that follows them.
    With,
    Select,
    Values,
    Insert,
    Update,
    Delete,
    Merge,
    /// Definitions and everything else.
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClauseSpan {
    pub clause: Clause,
    /// Starts at the keyword and ends where the next clause starts.
    pub range: Range<usize>,
}

/// The part of a statement something stands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Clause {
    With,
    Select,
    /// From `from` on, including the joins, but not their conditions.
    From,
    On,
    Using,
    Where,
    GroupBy,
    Having,
    Window,
    OrderBy,
    Limit,
    Values,
    /// `insert into` with the table.
    Into,
    /// The names in parentheses behind the table of an `insert`.
    InsertColumns,
    /// `update` with the table, or `delete from` with the table.
    Target,
    Set,
    OnConflict,
    Returning,
    /// The start of any other statement.
    Other,
}

/// A name as it is written, and what it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    /// Without quotes, and in the case the database keeps it in.
    pub text: String,
    pub quoted: bool,
    pub range: Range<usize>,
}

/// `with name (columns) as (…)`
#[derive(Debug, Clone, PartialEq)]
pub struct Cte {
    pub name: Name,
    pub columns: Vec<Name>,
    /// The query, once there is one.
    pub scope: Option<ScopeId>,
    /// From the name to the end of the query.
    pub range: Range<usize>,
    /// Whether it can use itself and those after it.
    pub recursive: bool,
}

/// Something in `from`, or the table a statement changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub kind: SourceKind,
    pub alias: Option<Name>,
    /// New names for its columns, as in `t (a, b)`.
    pub columns: Vec<Name>,
    /// With the alias.
    pub range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SourceKind {
    /// The name of a table or a CTE, with its schema if it is given.
    Table(Vec<Name>),
    Function(Vec<Name>),
    Subquery(ScopeId),
}

impl Source {
    /// How the rest of the query calls it.
    pub fn name(&self) -> Option<&str> {
        let own = match &self.kind {
            SourceKind::Table(path) | SourceKind::Function(path) => path.last(),
            SourceKind::Subquery(_) => None,
        };
        let name = self.alias.as_ref().or(own);
        name.map(|name| name.text.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputColumn {
    /// Its alias, or the name of the column or function it consists of.
    pub name: Option<Name>,
    pub value: OutputValue,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OutputValue {
    /// `*`, or `t.*` with the path to `t`.
    Star(Vec<Name>),
    /// Just a column.
    Column(Vec<Name>),
    /// Something computed, with its type if it ends in a cast.
    Expression(Option<String>),
}

/// The use of a name.
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    pub kind: ReferenceKind,
    /// `schema`, `table`, `column`, as many as are written.
    pub path: Vec<Name>,
    pub scope: ScopeId,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReferenceKind {
    /// Also a CTE.
    Table,
    /// Also an alias in `order by`, or a whole row.
    Column,
    /// A column of the table that is being changed, as in `set a = 1`.
    TargetColumn,
    Function,
    Type,
}

impl Analysis {
    /// Whether two names mean the same thing.
    pub fn same(&self, a: &str, b: &str) -> bool {
        fn lower(name: &str) -> impl Iterator<Item = char> {
            name.chars().flat_map(char::to_lowercase)
        }
        a == b || (self.ignores_case && lower(a).eq(lower(b)))
    }

    pub fn scope(&self, id: ScopeId) -> &Scope {
        &self.scopes[id.0]
    }

    /// The innermost scope around a position. Its ends belong to it.
    pub fn scope_at(&self, offset: usize) -> ScopeId {
        let around = self
            .scopes
            .iter()
            .rposition(|scope| scope.range.start <= offset && offset <= scope.range.end);
        ScopeId(around.unwrap_or(0))
    }

    /// The name at a position or directly before it.
    pub fn reference_at(&self, offset: usize) -> Option<&Reference> {
        let mut around = self
            .references
            .iter()
            .filter(|name| name.range.start <= offset && offset <= name.range.end);
        let first = around.next()?;
        Some(around.next().unwrap_or(first))
    }

    /// A scope and those around it whose tables it can use.
    fn visible(&self, from: ScopeId) -> impl Iterator<Item = (ScopeId, &Scope)> {
        let mut next = Some(from);
        let mut hidden = false;
        std::iter::from_fn(move || {
            loop {
                let id = next?;
                let scope = self.scope(id);
                next = scope.parent;
                let skip = std::mem::replace(&mut hidden, !scope.correlated);
                if !skip {
                    return Some((id, scope));
                }
            }
        })
    }

    /// Every table that can be used in a scope, the closest first, with the
    /// scope it belongs to.
    pub fn sources(&self, from: ScopeId) -> impl Iterator<Item = (ScopeId, &Source)> {
        self.visible(from)
            .flat_map(|(id, scope)| scope.sources.iter().map(move |source| (id, source)))
    }

    /// The table with this name or alias, as seen from a scope.
    pub fn source(&self, from: ScopeId, name: &str) -> Option<&Source> {
        self.sources(from)
            .map(|(_, source)| source)
            .find(|source| source.name().is_some_and(|own| self.same(own, name)))
    }

    /// Every `with` query that can be used in a scope, the closest first.
    pub fn ctes(&self, from: ScopeId) -> impl Iterator<Item = &Cte> {
        let mut below = None;
        std::iter::successors(Some(from), |id| self.scope(*id).parent).flat_map(move |id| {
            let scope = self.scope(id);
            let below = below.replace(scope.range.start);
            // The queries inside only know those before them.
            let known =
                move |cte: &&Cte| cte.recursive || below.is_none_or(|start| cte.range.end <= start);
            scope.ctes.iter().rev().filter(known)
        })
    }

    pub fn cte(&self, from: ScopeId, name: &str) -> Option<&Cte> {
        self.ctes(from).find(|cte| self.same(&cte.name.text, name))
    }
}

impl Scope {
    /// The last clause that starts before a position.
    pub fn clause_at(&self, offset: usize) -> Option<&ClauseSpan> {
        let before = |span: &&ClauseSpan| span.range.start < offset;
        self.clauses.iter().rev().find(before)
    }
}
