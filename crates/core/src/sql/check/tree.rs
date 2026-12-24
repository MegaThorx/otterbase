//! A statement that was understood completely. Only what checks need is kept.

use std::ops::Range;

use crate::sql::analysis::Name;

#[derive(Debug)]
pub enum Statement {
    Query(Query),
    Insert(Box<Insert>),
    Update(Box<Update>),
    Delete(Box<Delete>),
    /// `update` and `delete` of MySQL, which can have several tables.
    Modify(Box<Modify>),
}

#[derive(Debug, Default)]
pub struct With {
    pub ctes: Vec<Cte>,
    pub recursive: bool,
}

#[derive(Debug)]
pub struct Cte {
    pub name: Name,
    pub columns: Vec<Name>,
    pub body: Statement,
    /// From the name to the closing parenthesis.
    pub range: Range<usize>,
}

#[derive(Debug)]
pub struct Query {
    pub with: With,
    pub body: Body,
    pub order: Vec<Expr>,
    /// The numbers of `limit`, `offset`, and `fetch`.
    pub limit: Vec<Expr>,
    pub one_row: bool,
    pub range: Range<usize>,
}

#[derive(Debug)]
pub enum Body {
    Select(Box<Select>),
    Values(Vec<Vec<Expr>>),
    Table(Vec<Name>),
    /// `union` and the like.
    Set(Box<Query>, Box<Query>),
    Nested(Box<Query>),
}

#[derive(Debug, Default)]
pub struct Select {
    pub distinct_on: Vec<Expr>,
    pub output: Vec<Output>,
    pub from: Vec<From>,
    pub condition: Option<Expr>,
    pub group: Vec<Expr>,
    /// Also `rollup` and `cube`.
    pub grouping_sets: bool,
    /// Where another column to group by would go.
    pub group_end: Option<usize>,
    /// Where `group by` would go if there is none.
    pub condition_end: usize,
    pub having: Option<Expr>,
    pub windows: Vec<Expr>,
}

#[derive(Debug)]
pub struct Output {
    pub value: Expr,
    pub alias: Option<Name>,
}

#[derive(Debug)]
pub enum From {
    Item(Box<Item>),
    Join(Box<Join>),
}

#[derive(Debug)]
pub struct Item {
    pub source: Source,
    pub alias: Option<Name>,
    pub columns: Vec<Name>,
    pub lateral: bool,
    pub range: Range<usize>,
}

#[derive(Debug)]
pub enum Source {
    Table(Vec<Name>),
    /// `rows from (…)` has several.
    Functions {
        calls: Vec<Expr>,
        ordinality: bool,
        /// `as t (a int)` says which columns there are.
        defined: bool,
    },
    Query(Statement),
}

#[derive(Debug)]
pub struct Join {
    pub left: From,
    pub right: From,
    pub condition: Condition,
}

#[derive(Debug)]
pub enum Condition {
    Cross,
    /// `a join b` without any, which MySQL allows.
    Missing,
    Natural,
    On(Expr),
    Using(Vec<Name>),
}

#[derive(Debug)]
pub struct Insert {
    pub with: With,
    pub table: Vec<Name>,
    pub alias: Option<Name>,
    pub columns: Vec<Name>,
    /// `None` for `default values`.
    pub rows: Option<Query>,
    pub conflict: Option<Conflict>,
    pub duplicate: Option<Duplicate>,
    pub returning: Vec<Output>,
}

#[derive(Debug)]
pub struct Conflict {
    /// What the row collides on.
    pub target: Vec<Expr>,
    pub set: Vec<Assignment>,
    pub condition: Option<Expr>,
}

/// `on duplicate key update`
#[derive(Debug)]
pub struct Duplicate {
    /// What the new row and its columns are called.
    pub row: Option<(Name, Vec<Name>)>,
    pub set: Vec<(Vec<Name>, Expr)>,
}

#[derive(Debug)]
pub struct Modify {
    pub with: With,
    pub word: Range<usize>,
    /// The tables that rows are deleted from, if not from the only one.
    pub targets: Vec<Vec<Name>>,
    pub from: Vec<From>,
    /// Empty for `delete`.
    pub set: Vec<(Vec<Name>, Expr)>,
    pub condition: Option<Expr>,
    pub order: Vec<Expr>,
    pub limit: Option<Expr>,
    /// Where a `where` would go.
    pub end: usize,
    pub returning: Vec<Output>,
}

#[derive(Debug)]
pub struct Assignment {
    pub columns: Vec<Name>,
    pub value: Expr,
}

#[derive(Debug)]
pub struct Update {
    pub with: With,
    pub target: Item,
    pub set: Vec<Assignment>,
    pub from: Vec<From>,
    pub condition: Option<Expr>,
    /// Which rows a cursor is at.
    pub by_cursor: bool,
    /// Where a `where` would go.
    pub end: usize,
    pub returning: Vec<Output>,
    pub word: Range<usize>,
}

#[derive(Debug)]
pub struct Delete {
    pub with: With,
    pub target: Item,
    pub from: Vec<From>,
    pub condition: Option<Expr>,
    pub by_cursor: bool,
    pub end: usize,
    pub returning: Vec<Output>,
    pub word: Range<usize>,
}

#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub range: Range<usize>,
}

#[derive(Debug)]
pub enum ExprKind {
    Null,
    /// Also parameters, whose value nobody knows.
    Constant,
    /// A number as it is written, which can point at a column.
    Number(usize),
    Column(Vec<Name>),
    /// `*` or `t.*`
    Star(Vec<Name>),
    Call(Box<Call>),
    And(Vec<Expr>),
    /// An operator between two values.
    Binary(String, Box<(Expr, Expr)>),
    /// The value of a column or function under its own name, with another type.
    Cast(Box<Expr>),
    Query(Box<Statement>),
    Exists(Box<Statement>),
    /// Anything made of other expressions.
    Other(Vec<Expr>),
}

#[derive(Debug)]
pub struct Call {
    pub path: Vec<Name>,
    pub arguments: Vec<Expr>,
    /// What is inside of `filter`, `order by`, and `over`.
    pub extra: Vec<Expr>,
    pub over: bool,
    /// Built into the language, so no catalog has it.
    pub special: bool,
}

impl Expr {
    /// The parts of it, without going into queries.
    pub fn children(&self) -> Vec<&Expr> {
        match &self.kind {
            ExprKind::Call(call) => call.arguments.iter().chain(&call.extra).collect(),
            ExprKind::And(parts) | ExprKind::Other(parts) => parts.iter().collect(),
            ExprKind::Binary(_, sides) => vec![&sides.0, &sides.1],
            ExprKind::Cast(inner) => vec![inner],
            _ => Vec::new(),
        }
    }
}
