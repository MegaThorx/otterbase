//! The statements that create what a [`Catalog`] describes.
//!
//! Everything is written from the catalog alone, without asking a server, so
//! it works just as well for a catalog that was designed or changed here.
//! Read one with [`Introspect::definitions`], or for a single object with
//! [`Introspect::object`]; without definitions, views and routines are missing.
//!
//! [`Introspect::definitions`]: crate::catalog::Introspect::definitions
//! [`Introspect::object`]: crate::catalog::Introspect::object

pub(crate) mod order;

use std::fmt;

use crate::catalog::{Catalog, Column, ObjectRef};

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
