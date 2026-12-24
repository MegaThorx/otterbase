//! The statements that create what a [`Catalog`] describes.
//!
//! Everything is written from the catalog alone, without asking a server, so
//! it works just as well for a catalog that was designed or changed here.
//! Read one with [`Introspect::definitions`], or for a single object with
//! [`Introspect::object`]; without definitions, views and routines are missing.
//!
//! [`Introspect::definitions`]: crate::catalog::Introspect::definitions
//! [`Introspect::object`]: crate::catalog::Introspect::object

mod action;
mod apply;
mod design;
mod edit;
mod features;
pub(crate) mod order;
mod plan;
mod text;

use std::fmt;

use crate::catalog::{
    Catalog, Column, Constraint, ForeignKey, Index, IndexKey, ObjectKind, ObjectName, ObjectRef,
    Policy, Relation,
};

pub use action::{Action, Bound};
pub use apply::{Applied, Apply, ApplyError, ApplyEvent, Baseline, apply};
pub use design::{DesignColumn, Problem, TableDesign, same_objects};
pub use edit::{Changed, TypeDesign, TypePart};
pub use features::Features;
pub use plan::{Change, ChangeOptions, Plan, PlanStep, Renames, Rescue, Warning};
pub use text::{
    TextChange, TextHeader, TextPlan, as_known, definition, has_text, place_in_text, save_text,
};

/// Writes DDL for one kind of database. Get it from
/// [`Dialect::ddl`](crate::Dialect::ddl).
pub trait DdlWriter: Send + Sync + 'static {
    /// Creates one object with everything that belongs to it: a table with its
    /// indexes, triggers, and partitions, a schema with its contents. `None`
    /// if the catalog doesn't have it.
    fn create(&self, catalog: &Catalog, object: &ObjectRef, options: Options) -> Option<Script>;

    /// Creates everything of the user's that the catalog holds, in an order
    /// that works in an empty database. Roles belong to the server as a whole,
    /// so they aren't part of it.
    fn create_all(&self, catalog: &Catalog, options: Options) -> Script;

    /// Refuses to work, as the server does, while something else needs the
    /// object.
    fn drop(&self, object: &ObjectRef) -> String;

    /// A column as it is written in `CREATE TABLE` or `ADD COLUMN`.
    fn column(&self, column: &Column) -> String;

    /// Whether [`alter`](Self::alter) and [`act`](Self::act) work here. If not,
    /// nothing that changes objects is offered.
    fn can_alter(&self) -> bool {
        false
    }

    fn features(&self) -> Features {
        Features::default()
    }

    /// Whether objects of this kind can have a comment.
    fn has_comment(&self, _kind: ObjectKind) -> bool {
        true
    }

    fn can_rename(&self, _kind: ObjectKind) -> bool {
        true
    }

    /// Turns one state into the other, with as little as possible. `None` if
    /// this isn't supported.
    fn alter(&self, _change: Change<'_>) -> Option<Plan> {
        None
    }

    /// Why the database wouldn't take a table like this, as far as it is known
    /// without asking. `name_of` tells what a column is called on screen.
    fn problems(&self, _: &Relation, _: &dyn Fn(&str) -> String) -> Vec<String> {
        Vec::new()
    }

    /// The types that are always there, the usual ones first.
    fn type_names(&self) -> &'static [&'static str] {
        &[]
    }

    /// The kinds of index that are always there, the usual one first.
    fn index_methods(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether [`alter`](Self::alter) has nothing to do for a table or view.
    /// `None` if whatever is written differently is different, too.
    fn is_same(&self, _now: &Relation, _wanted: &Relation) -> Option<bool> {
        None
    }

    /// What differs about two tables although [`Relation`] doesn't say so, and
    /// no script changes it.
    fn unseen(&self, _now: &Relation, _wanted: &Relation) -> Option<&'static str> {
        None
    }

    /// Whether two texts of a part mean the same, for a database that keeps definitions
    /// as somebody wrote them.
    fn is_same_text(&self, a: &str, b: &str) -> bool {
        a == b
    }

    /// The steps of something that needs no comparison. None if the database
    /// can't do it.
    fn act(&self, _action: &Action<'_>) -> Vec<PlanStep> {
        Vec::new()
    }

    /// Reads which view, routine, trigger, or rule a statement creates.
    fn text_header(&self, _sql: &str) -> Option<TextHeader> {
        None
    }

    /// How to save a definition that somebody has written. The error is ready to
    /// show. `None` if the database can replace definitions, or drop and create
    /// them in one transaction, so that nothing special is needed.
    fn save_text(&self, _change: &TextChange<'_>) -> Option<Result<Plan, String>> {
        None
    }

    /// The catalog as it is once these have their new names, also inside of
    /// definitions.
    fn rename(&self, catalog: &Catalog, _renames: &Renames) -> Catalog {
        catalog.clone()
    }

    /// `wanted` with the owners that its objects have in `now`, and without any
    /// for new ones. `None` if definitions don't mention owners.
    fn keep_owners(&self, _now: &Catalog, _wanted: &Catalog) -> Option<Catalog> {
        None
    }

    /// The statement that keeps others from changing the definition of an
    /// object until the end of the transaction, if there is one for it.
    fn lock(&self, _object: &ObjectRef) -> Option<String> {
        None
    }

    /// The statement that lets a transaction see names the way a new session
    /// does, after the catalog was read on it.
    fn usual_names(&self) -> Option<&'static str> {
        None
    }

    /// The statement that sets a session up to run a plan whose steps are each
    /// final, where there is no transaction to do that for.
    fn for_session(&self) -> Option<&'static str> {
        None
    }

    /// What has to run right before and after a step, so that it doesn't change
    /// more than it says.
    fn around(&self, _step: &Step) -> Option<(&'static str, &'static str)> {
        None
    }

    /// Writes the definition of a part of a table from its other fields, for
    /// parts that were made or changed here. What a server has written stays
    /// better as it is.
    fn define(&self, _part: Part<'_>) -> String {
        String::new()
    }

    /// The name the database itself keeps for a type, such as `integer` for
    /// `int`, so that two of them can be compared.
    fn canonical_type(&self, name: &str) -> String {
        name.trim().to_owned()
    }

    /// A name with its schema, as it is written in SQL.
    fn name(&self, name: &ObjectName) -> String;

    /// The other way round. The schema is empty if it isn't there. `None` if
    /// it isn't a name.
    fn read_name(&self, sql: &str) -> Option<ObjectName>;

    /// Where the code of a routine, trigger, or event stands in its
    /// definition. `None` if the server keeps names in there and in views up
    /// to date, or if a plan isn't what changes them.
    fn code(&self, _definition: &str) -> Option<Code> {
        None
    }

    /// Lists the schemas and names of views and routines whose text this user
    /// can't read, for servers with [`code`](Self::code).
    fn unread_code(&self) -> Option<&'static str> {
        None
    }

    /// The name that an expression consists of, if it is nothing else.
    fn plain_name(&self, _expression: &str) -> Option<String> {
        None
    }

    /// Reads what an index is sorted by, as it stands between the parentheses.
    fn index_keys(&self, _sql: &str) -> Vec<IndexKey> {
        Vec::new()
    }

    /// The other way round.
    fn index_key(&self, key: &IndexKey) -> String {
        key.expression.clone()
    }

    /// Splits a statement that creates a routine. `None` if it isn't one.
    fn routine_header(&self, _sql: &str) -> Option<RoutineHeader> {
        None
    }
}

/// See [`DdlWriter::define`].
#[derive(Debug, Clone, Copy)]
pub enum Part<'a> {
    /// `FOREIGN KEY …`, as it stands behind the name of the constraint.
    ForeignKey(&'a ForeignKey),
    /// `PRIMARY KEY …` or `UNIQUE …`. Of a check and an exclusion constraint,
    /// the definition is all there is.
    Constraint(&'a Constraint),
    /// `CREATE INDEX …`
    Index(&'a ObjectName, &'a Index),
    /// `CREATE POLICY …`
    Policy(&'a ObjectName, &'a Policy),
}

/// What stands before the body of a routine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoutineHeader {
    /// The schema is empty if it isn't written.
    pub name: ObjectName,
    /// Where the name stands, with its schema.
    pub name_range: std::ops::Range<usize>,
    pub is_procedure: bool,
    pub or_replace: bool,
    pub arguments: Vec<Argument>,
}

/// See [`DdlWriter::code`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Code {
    /// It starts early enough for all names of other objects.
    pub body: std::ops::Range<usize>,
    /// Arguments and variables, in lower case.
    pub variables: Vec<String>,
    /// Names that mean one of those, or a column of a trigger's own row, which
    /// goes along with the table.
    pub own: Vec<std::ops::Range<usize>>,
}

/// An argument of a routine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Argument {
    pub mode: ArgumentMode,
    pub name: Option<String>,
    pub type_name: String,
    pub default: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ArgumentMode {
    #[default]
    In,
    Out,
    InOut,
    Variadic,
    /// A column of `RETURNS TABLE`.
    Table,
}

/// What to write besides the objects themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub owners: bool,
    pub privileges: bool,
    pub comments: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            owners: true,
            privileges: true,
            comments: true,
        }
    }
}

/// Statements in the order they have to run. Its `Display` is the finished
/// text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Script {
    pub steps: Vec<Step>,
    /// What stands behind statements that hold semicolons themselves, for
    /// databases whose tools need that said with `DELIMITER`.
    pub delimiter: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// What the statement creates or changes. A part of a table stands under
    /// the name of the table.
    pub object: ObjectRef,
    /// One statement without its semicolon.
    pub sql: String,
}

impl Script {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

impl fmt::Display for Script {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut before: Option<&Step> = None;
        for step in &self.steps {
            // Short statements about the same object stand together.
            if let Some(before) = before
                && (before.sql.contains('\n')
                    || step.sql.contains('\n')
                    || before.object != step.object
                    || first_word(&before.sql) != first_word(&step.sql))
            {
                writeln!(f)?;
            }
            match self.delimiter.filter(|_| step.sql.contains(';')) {
                Some(end) => writeln!(f, "DELIMITER {end}\n{}{end}\nDELIMITER ;", step.sql)?,
                None => writeln!(f, "{};", step.sql)?,
            }
            before = Some(step);
        }
        Ok(())
    }
}

fn first_word(sql: &str) -> &str {
    sql.split(' ').next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{ObjectKind, ObjectName};

    #[test]
    fn bodies_stand_between_delimiters() {
        let step = |sql: &str| Step {
            object: ObjectRef::schema("s"),
            sql: sql.into(),
        };
        let mut script = Script {
            steps: vec![step("CREATE a"), step("CREATE b; END")],
            delimiter: Some("//"),
        };
        let expected = "CREATE a;\nDELIMITER //\nCREATE b; END//\nDELIMITER ;\n";
        assert_eq!(script.to_string(), expected);
        script.delimiter = None;
        assert_eq!(script.to_string(), "CREATE a;\nCREATE b; END;\n");
    }

    #[test]
    fn short_statements_stand_together() {
        let step = |name: &str, sql: &str| Step {
            object: ObjectRef::new(ObjectKind::Sequence, ObjectName::new("s", name)),
            sql: sql.into(),
        };
        let script = Script {
            steps: vec![
                step("a", "CREATE a"),
                step("a", "COMMENT 1"),
                step("a", "COMMENT 2"),
                step("b", "COMMENT 3"),
                step("b", "CREATE (\n)"),
            ],
            delimiter: None,
        };
        assert_eq!(
            script.to_string(),
            "CREATE a;\n\nCOMMENT 1;\nCOMMENT 2;\n\nCOMMENT 3;\n\nCREATE (\n);\n"
        );
    }
}
