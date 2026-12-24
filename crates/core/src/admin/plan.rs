use serde::{Deserialize, Serialize};

use crate::catalog::ObjectName;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExplainOptions {
    /// Run the statement and measure. Without it the server only estimates.
    pub analyze: bool,
    /// The statement has `$1` in place of values, as in the statistics about
    /// statements.
    pub generic: bool,
}

/// What happens when a statement that changes something is measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measuring {
    /// For the user, who decides about it.
    pub about: String,
    /// Whether the changes can be undone.
    pub can_roll_back: bool,
    /// Whether the server really makes the changes, so that they can be kept.
    pub changes_rows: bool,
}

impl Default for Measuring {
    fn default() -> Self {
        Self {
            about: "To measure this statement, the server has to run it. In a transaction that is \
                    rolled back, its changes don't stay. Numbers taken from sequences stay used, \
                    and so does everything that functions or triggers do outside of the database. \
                    Rows it changes are locked until it is done."
                .to_owned(),
            can_roll_back: true,
            changes_rows: true,
        }
    }
}

/// How a server runs a statement: a tree of steps, each of which gets its
/// rows from those below it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// Every step before those below it. The first is the root.
    pub nodes: Vec<PlanNode>,
    /// The statement really ran, so there are measured numbers.
    pub analyzed: bool,
    /// Milliseconds.
    pub planning_time: Option<f64>,
    pub execution_time: Option<f64>,
    /// Time spent compiling expressions, which is part of the execution.
    pub compile_time: Option<f64>,
    /// Triggers and constraints: name, milliseconds, and calls.
    pub triggers: Vec<(String, f64, f64)>,
    /// Settings of the planner that aren't the default.
    pub settings: Vec<(String, String)>,
    /// In the form everybody knows from the command line.
    pub text: String,
    /// As the server sent it.
    pub raw: String,
    /// What a block is, such as `Blocks of 8 KB`.
    pub blocks: &'static str,
}

/// One step. Times are in milliseconds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanNode {
    pub parent: Option<usize>,
    pub depth: usize,
    /// Such as `Seq Scan`.
    pub kind: String,
    /// What it works on: a table, an index, or a function.
    pub target: Option<String>,
    pub relation: Option<ObjectName>,
    pub alias: Option<String>,
    pub index: Option<String>,
    /// The name of the subquery it is the root of.
    pub subplan: Option<String>,
    pub startup_cost: f64,
    pub total_cost: f64,
    /// The part of the cost that isn't from the steps below.
    pub own_cost: f64,
    /// For each time it runs.
    pub estimated_rows: f64,
    /// The server said nothing about this step, so the rows are only those
    /// expected from the steps below.
    pub has_no_estimate: bool,
    pub width: f64,
    pub actual: Option<Actual>,
    /// Only of this step.
    pub buffers: Option<Buffers>,
    /// Which rows it lets through.
    pub filter: Option<String>,
    /// How it finds rows in an index.
    pub index_condition: Option<String>,
    /// Rows it read and threw away because of a condition, in all loops.
    pub removed_rows: Option<f64>,
    /// What didn't fit into memory and went to the disk.
    pub spilled_bytes: Option<f64>,
    /// Memory that would have been enough, as a guess.
    pub needed_memory: Option<f64>,
    /// Rows an index alone couldn't answer for.
    pub heap_fetches: Option<f64>,
    /// Everything else the server says, for reading.
    pub details: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Actual {
    /// On average for each loop.
    pub rows: f64,
    pub loops: f64,
    /// All loops together, by the clock on the wall.
    pub time: f64,
    /// The part that isn't from the steps below.
    pub own_time: f64,
    pub startup: f64,
}

impl Actual {
    /// Of all loops together.
    pub fn total_rows(&self) -> f64 {
        self.rows * self.loops
    }

    /// It was never needed.
    pub fn is_skipped(&self) -> bool {
        self.loops == 0.
    }
}

/// Blocks a step touched.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Buffers {
    pub hit: f64,
    pub read: f64,
    pub dirtied: f64,
    pub written: f64,
    pub temp_read: f64,
    pub temp_written: f64,
}

impl Buffers {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// These without those of the steps below, which the server includes.
    pub fn without(self, below: &Self) -> Self {
        let less = |a: f64, b: f64| (a - b).max(0.);
        Self {
            hit: less(self.hit, below.hit),
            read: less(self.read, below.read),
            dirtied: less(self.dirtied, below.dirtied),
            written: less(self.written, below.written),
            temp_read: less(self.temp_read, below.temp_read),
            temp_written: less(self.temp_written, below.temp_written),
        }
    }

    pub fn plus(self, other: &Self) -> Self {
        Self {
            hit: self.hit + other.hit,
            read: self.read + other.read,
            dirtied: self.dirtied + other.dirtied,
            written: self.written + other.written,
            temp_read: self.temp_read + other.temp_read,
            temp_written: self.temp_written + other.temp_written,
        }
    }
}

/// How much of the whole a step is responsible for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Weight {
    Light,
    Notable,
    Heavy,
}

impl PlanNode {
    /// How many times more rows came than expected, or fewer, as a number
    /// above 1 either way. `None` if it didn't run.
    pub fn misjudged(&self) -> Option<Misjudged> {
        let actual = self.actual.filter(|actual| !actual.is_skipped())?;
        if self.has_no_estimate {
            return None;
        }
        // The server never expects less than one row.
        let (came, expected) = (actual.rows.max(1.), self.estimated_rows.max(1.));
        Some(match came >= expected {
            true => Misjudged::More(came / expected),
            false => Misjudged::Fewer(expected / came),
        })
    }

    /// `Seq Scan on orders`
    pub fn title(&self) -> String {
        match &self.target {
            Some(target) => format!("{} on {target}", self.kind),
            None => self.kind.clone(),
        }
    }
}

/// How wrong the estimate of rows was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Misjudged {
    /// This many times more rows came.
    More(f64),
    /// This many times fewer rows came.
    Fewer(f64),
}

impl Misjudged {
    pub fn factor(self) -> f64 {
        match self {
            Self::More(factor) | Self::Fewer(factor) => factor,
        }
    }
}

/// Where a step goes in a drawing, in steps from the left and from the top.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Place {
    pub column: f32,
    pub row: f32,
}

impl Plan {
    pub fn root(&self) -> Option<&PlanNode> {
        self.nodes.first()
    }

    pub fn children(&self, of: usize) -> impl Iterator<Item = usize> + '_ {
        let nodes = self.nodes.iter().enumerate();
        nodes
            .skip(of + 1)
            .take_while(move |(_, node)| node.depth > self.nodes[of].depth)
            .filter(move |(_, node)| node.parent == Some(of))
            .map(|(ix, _)| ix)
    }

    /// The share of the whole time that this step took itself, between 0 and
    /// 1. Without measured times it goes by the cost.
    pub fn share(&self, node: usize) -> f64 {
        let own = |node: &PlanNode| match (self.analyzed, node.actual) {
            (true, actual) => actual.map_or(0., |actual| actual.own_time),
            _ => node.own_cost,
        };
        let all: f64 = self.nodes.iter().map(own).sum();
        match all > 0. {
            true => own(&self.nodes[node]) / all,
            false => 0.,
        }
    }

    /// Whether the server says how expensive the steps are, and not only which
    /// ones there are.
    pub fn has_numbers(&self) -> bool {
        self.analyzed
            || self
                .nodes
                .iter()
                .any(|node| node.total_cost > 0. || node.estimated_rows > 0.)
    }

    pub fn weight(&self, node: usize) -> Weight {
        match self.share(node) {
            0.4.. if self.nodes.len() > 1 => Weight::Heavy,
            0.15.. if self.nodes.len() > 1 => Weight::Notable,
            _ => Weight::Light,
        }
    }

    /// Lays the steps out as a tree, with the root at the left.
    pub fn places(&self) -> Vec<Place> {
        let mut places = vec![Place::default(); self.nodes.len()];
        let mut next_row = 0.;
        // Backwards, a step comes after all of those below it.
        let mut rows: Vec<Option<(f32, f32)>> = vec![None; self.nodes.len()];
        for (ix, node) in self.nodes.iter().enumerate() {
            places[ix].column = node.depth as f32;
            let is_leaf = self
                .nodes
                .get(ix + 1)
                .is_none_or(|next| next.parent != Some(ix));
            if is_leaf {
                rows[ix] = Some((next_row, next_row));
                next_row += 1.;
            }
        }
        for ix in (0..self.nodes.len()).rev() {
            let (first, last) = rows[ix].unwrap_or_default();
            let row = (first + last) / 2.;
            places[ix].row = row;
            if let Some(parent) = self.nodes[ix].parent {
                let range = rows[parent].get_or_insert((row, row));
                *range = (range.0.min(row), range.1.max(row));
            }
        }
        places
    }
}

/// What is known about the tables of a plan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanFacts {
    pub tables: Vec<TableFacts>,
    /// Memory a sort or hash may use, in bytes.
    pub work_memory: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableFacts {
    pub name: ObjectName,
    /// How the statement calls it, for servers whose plans don't tell which
    /// table that is.
    pub alias: String,
    pub rows: Option<f64>,
    pub columns: Vec<String>,
    /// The columns of each complete index, in their order. An expression is
    /// spelled out.
    pub indexes: Vec<Vec<String>>,
    pub is_analyzed: bool,
    /// Rows that changed since.
    pub changed_rows: f64,
    /// The table it is a part of, where an index belongs.
    pub parent: Option<ObjectName>,
}

impl PlanFacts {
    pub fn table(&self, name: &ObjectName) -> Option<&TableFacts> {
        self.tables.iter().find(|table| table.name == *name)
    }

    pub fn aliased(&self, alias: &str) -> Option<&TableFacts> {
        self.tables.iter().find(|table| table.alias == alias)
    }
}

/// Something that could make a statement faster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tip {
    pub kind: TipKind,
    /// The step it is about.
    pub node: usize,
    pub title: String,
    /// What in the plan led to it, and what it would change.
    pub why: String,
    /// To run, if it can be fixed that way.
    pub sql: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TipKind {
    MissingIndex,
    WrongEstimate,
    Spill,
    WastedRows,
    Vacuum,
    Compilation,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(parent: Option<usize>, depth: usize, own_cost: f64) -> PlanNode {
        PlanNode {
            parent,
            depth,
            own_cost,
            ..PlanNode::default()
        }
    }

    fn plan() -> Plan {
        Plan {
            nodes: vec![
                node(None, 0, 1.),
                node(Some(0), 1, 2.),
                node(Some(1), 2, 5.),
                node(Some(1), 2, 1.),
                node(Some(0), 1, 1.),
            ],
            ..Plan::default()
        }
    }

    #[test]
    fn a_step_stands_between_those_below() {
        let plan = plan();
        assert_eq!(plan.children(0).collect::<Vec<_>>(), [1, 4]);
        assert_eq!(plan.children(1).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(plan.children(4).count(), 0);
        let rows: Vec<_> = plan.places().iter().map(|place| place.row).collect();
        assert_eq!(rows, [1.25, 0.5, 0., 1., 2.]);
        assert_eq!(plan.places()[2].column, 2.);
        assert!(Plan::default().places().is_empty());
    }

    #[test]
    fn weighs_by_cost_until_it_ran() {
        let mut plan = plan();
        assert_eq!(plan.share(2), 0.5);
        assert_eq!(plan.weight(2), Weight::Heavy);
        assert_eq!(plan.weight(1), Weight::Notable);
        plan.analyzed = true;
        plan.nodes[3].actual = Some(Actual {
            own_time: 3.,
            loops: 1.,
            ..Actual::default()
        });
        assert_eq!(plan.share(3), 1.);
        assert_eq!(plan.weight(2), Weight::Light);
    }

    #[test]
    fn estimates_are_off_in_both_directions() {
        let node = |estimated_rows, rows| PlanNode {
            estimated_rows,
            actual: Some(Actual {
                rows,
                loops: 1.,
                ..Actual::default()
            }),
            ..PlanNode::default()
        };
        assert_eq!(node(10., 1000.).misjudged(), Some(Misjudged::More(100.)));
        assert_eq!(node(50., 0.).misjudged(), Some(Misjudged::Fewer(50.)));
        assert_eq!(node(1., 0.).misjudged().unwrap().factor(), 1.);
        assert_eq!(PlanNode::default().misjudged(), None);
    }
}
