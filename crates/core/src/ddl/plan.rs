//! What it takes to turn one state of a database into another.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{Options, Script, Step};
use crate::catalog::{Catalog, ObjectKind, ObjectName, ObjectRef};

/// Two states of the same objects. Get a [`Plan`] from
/// [`DdlWriter::alter`](super::DdlWriter::alter).
///
/// What only `from` has is dropped, what only `to` has is created. Both must
/// have been read with [`Introspect::definitions`], or be made from such a
/// catalog. Only schemas that both have loaded are compared. Things that
/// depend on a changed object can only be dealt with if `from` and `to` have
/// them; [`Introspect::with_dependents`] reads them for one object.
///
/// [`Introspect::definitions`]: crate::catalog::Introspect::definitions
/// [`Introspect::with_dependents`]: crate::catalog::Introspect::with_dependents
#[derive(Clone, Copy)]
pub struct Change<'a> {
    pub from: &'a Catalog,
    pub to: &'a Catalog,
    pub renames: &'a Renames,
    pub options: &'a ChangeOptions,
}

/// What has another name now but is still the same thing. A comparison can't
/// know this: without it, one is dropped and the other created.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Renames {
    /// Schemas, relations, sequences, types, and routines as they were called,
    /// and their new name. Another schema moves them.
    pub objects: Vec<(ObjectRef, ObjectName)>,
    /// The old name of the relation or composite type, the old name of its
    /// column, and the new one.
    pub columns: Vec<(ObjectName, String, String)>,
    /// The old name of the enum, the old label, and the new one.
    pub labels: Vec<(ObjectName, String, String)>,
}

impl Renames {
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.columns.is_empty() && self.labels.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChangeOptions {
    /// Which of these to compare as well.
    #[serde(skip)]
    pub include: Options,
    /// The first number of the server's version, which has to run the plan.
    pub major: u32,
    /// Build and drop indexes of existing tables without blocking writes.
    /// That takes longer and can't be undone together with the rest.
    pub concurrently: bool,
    /// Statements to create objects with, in place of what the catalog says.
    /// They are for text that somebody wrote.
    pub texts: Vec<(ObjectRef, String)>,
    /// Drop and create these even if they could be changed.
    pub recreate: Vec<ObjectRef>,
}

impl Default for ChangeOptions {
    fn default() -> Self {
        Self {
            include: Options::default(),
            major: u32::MAX,
            concurrently: false,
            texts: Vec::new(),
            recreate: Vec::new(),
        }
    }
}

/// Statements in the order they have to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<PlanStep>,
    /// See [`Script::delimiter`].
    pub delimiter: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStep {
    pub step: Step,
    pub warnings: Vec<Warning>,
    /// Doesn't work together with the others in one transaction, so what came
    /// before is final by then.
    pub alone: bool,
    /// Only sets the session up for the others, keeps others away for a moment,
    /// or tries something and takes it back. Nothing is different after it.
    pub session: bool,
    /// What to do if it fails.
    pub rescue: Option<Rescue>,
    /// It only checks something: each row that it returns is a mistake, and
    /// this says which.
    pub must_be_empty: Option<String>,
}

/// Puts back what the steps before one have taken away, for databases that
/// can't do that by themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rescue {
    /// How many of the steps right before it are undone by this. Those that
    /// only set up the session don't count.
    pub steps: usize,
    pub sql: Vec<String>,
}

impl PlanStep {
    pub fn new(object: ObjectRef, sql: impl Into<String>) -> Self {
        Self {
            step: Step {
                object,
                sql: sql.into(),
            },
            warnings: Vec::new(),
            alone: false,
            session: false,
            rescue: None,
            must_be_empty: None,
        }
    }

    pub fn warn(mut self, warning: Warning) -> Self {
        self.warnings.push(warning);
        self
    }

    pub fn alone(mut self) -> Self {
        self.alone = true;
        self
    }

    /// See the field of this name.
    pub fn must_be_empty(mut self, message: impl Into<String>) -> Self {
        (self.must_be_empty, self.session) = (Some(message.into()), true);
        self
    }

    /// See the field of this name.
    pub fn session(mut self) -> Self {
        self.session = true;
        self
    }
}

/// What to know before a step runs. Each reads as a sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// Data is gone afterwards.
    LosesData(String),
    /// Whether it works depends on the rows that are there.
    MayFail(String),
    /// All rows are written again, during which nobody can use the table.
    Rewrites,
    /// All rows are read, during which nobody can use the table.
    Scans,
    /// All rows are written again. If it `blocks`, nobody can change rows
    /// meanwhile, but reading works.
    Copies { blocks: bool },
    /// Nobody can change rows while it runs, but reading works.
    BlocksWrites,
    /// It can't be taken back together with the rest.
    OutsideTransaction,
    /// Anything else worth knowing.
    Note(String),
}

impl Warning {
    /// Whether something can be lost or go wrong, rather than take long.
    pub fn is_serious(&self) -> bool {
        matches!(self, Self::LosesData(_) | Self::MayFail(_))
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LosesData(text) | Self::MayFail(text) | Self::Note(text) => text,
            Self::Rewrites => "Rewrites the whole table. Nobody can use it meanwhile.",
            Self::Scans => "Reads the whole table. Nobody can use it meanwhile.",
            Self::Copies { blocks: false } => "Copies the whole table, which can take a while.",
            Self::Copies { blocks: true } => {
                "Copies the whole table. Nobody can change its rows meanwhile."
            }
            Self::BlocksWrites => "Nobody can change rows of the table while this runs.",
            Self::OutsideTransaction => {
                "Runs outside of a transaction, so it can't be undone together with the rest."
            }
        })
    }
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Without the warnings.
    pub fn script(&self) -> Script {
        Script {
            delimiter: self.delimiter,
            steps: self.steps.iter().map(|step| step.step.clone()).collect(),
        }
    }

    /// Whether it can stop with a part of it done.
    pub fn can_stop_halfway(&self) -> bool {
        let groups = self.transactions().into_iter();
        let changes = |group: &std::ops::Range<usize>| {
            let mut steps = self.steps[group.clone()].iter();
            steps.any(|step| !step.session)
        };
        groups.filter(changes).count() > 1
    }

    /// How many of the first steps change something.
    pub fn count(&self, first: usize) -> usize {
        let steps = self.steps.iter().take(first);
        steps.filter(|step| !step.session).count()
    }

    /// The steps in groups that each run in one transaction.
    pub fn transactions(&self) -> Vec<std::ops::Range<usize>> {
        let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
        for (ix, step) in self.steps.iter().enumerate() {
            match groups.last_mut() {
                Some(last) if !step.alone && !self.steps[last.start].alone => last.end = ix + 1,
                _ => groups.push(ix..ix + 1),
            }
        }
        groups
    }

    /// Objects that are dropped and created again, although nobody asked for
    /// it, because they depend on something that changes.
    pub fn recreated(&self) -> Vec<&ObjectRef> {
        let mut found: Vec<&ObjectRef> = Vec::new();
        for (ix, step) in self.steps.iter().enumerate() {
            let object = &step.step.object;
            let whole = matches!(
                object.kind,
                ObjectKind::Relation(_) | ObjectKind::Routine(_) | ObjectKind::Type(_)
            );
            if whole
                && step.step.sql.starts_with("DROP ")
                && !found.contains(&object)
                && self.steps[ix + 1..].iter().any(|later| {
                    let word = later.step.sql.trim_start().get(..7).unwrap_or_default();
                    later.step.object == *object && word.eq_ignore_ascii_case("CREATE ")
                })
            {
                found.push(object);
            }
        }
        found
    }
}

/// The finished text.
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.script().fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_that_stand_alone_split_the_transaction() {
        let step = |sql: &str| PlanStep::new(ObjectRef::schema("a"), sql);
        let plan = Plan {
            steps: vec![
                step("1"),
                step("2"),
                step("3").alone(),
                step("4"),
                step("5"),
            ],
            delimiter: None,
        };
        assert_eq!(plan.transactions(), [0..2, 2..3, 3..5]);
        assert!(Plan::default().transactions().is_empty());
        let twice = Plan {
            steps: vec![step("1").alone(), step("2").alone()],
            delimiter: None,
        };
        assert_eq!(twice.transactions(), [0..1, 1..2]);
        assert!(twice.can_stop_halfway());
        let mut once = twice;
        once.steps[0].session = true;
        assert!(!once.can_stop_halfway());
        assert_eq!((once.count(1), once.count(2)), (0, 1));
    }
}
