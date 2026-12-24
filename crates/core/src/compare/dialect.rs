//! What reading and changing rows side by side needs to know about a database.

use super::value::{Meaning, Shape};
use crate::{
    TypeCategory,
    catalog::{Column, ObjectName, Relation},
};

/// A default that every database has in some form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownDefault {
    Null,
    /// A number, a text, or anything else as text.
    Value(String),
    Now,
    Uuid,
}

/// What a new column has to do besides holding values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Role {
    /// Part of a primary key, a unique constraint, or an index.
    pub is_key: bool,
    /// Refers to a column of another table, or is referred to.
    pub is_reference: bool,
    /// Counts up by itself.
    pub is_numbered: bool,
}

/// A type for a new column.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MappedType {
    pub name: String,
    /// Set if text isn't told apart as precisely otherwise.
    pub collation: Option<String>,
    /// What could be a surprise, such as `is stored as text`.
    pub note: Option<String>,
}

/// Names are quoted already, unless they are an [`ObjectName`].
pub trait RowDialect: Send + Sync {
    /// What a column of this type can hold.
    fn shape(&self, type_name: &str, category: TypeCategory) -> Shape;

    /// The same for a column whose table matters as well.
    fn column_shape(&self, _table: &Relation, column: &Column) -> Shape {
        self.shape(&column.type_name, column.category)
    }

    /// Makes a session write every value the same way and lose nothing, and
    /// sort keys of up to so many bytes.
    fn settings(&self, key_bytes: u64) -> Vec<String>;

    /// Goes ahead of writing, after [`settings`](Self::settings), so that
    /// nothing is changed to make it fit.
    fn strict(&self) -> Option<&'static str>;

    /// What a script with values in it has to start with, so that they are read
    /// as they are meant.
    fn script_settings(&self) -> &'static [&'static str];

    /// Reads a column with every digit it has.
    fn read(&self, column: &str, shape: &Shape) -> String;

    /// Puts rows in the order of [`Meaning::order`].
    fn order(&self, column: &str, shape: &Shape, meaning: Meaning) -> String;

    /// Whether two columns of the same type are equal, down to upper and lower
    /// case.
    fn same(&self, a: &str, b: &str, shape: &Shape, nullable: bool) -> String;

    /// Where a table that only this session sees goes, for rows of `table`.
    fn stage(&self, table: &ObjectName, number: usize) -> ObjectName;

    /// An index for the columns of such a table that find a row, where the
    /// database makes none by itself.
    fn stage_key(&self, _stage: &ObjectName, _columns: &str) -> Option<String> {
        None
    }

    /// Goes after a `select` from the table `t` and others, to keep others
    /// from changing its rows.
    fn lock(&self) -> &'static str;

    /// Changes rows of `table`, called `t`, to what `stage`, called `s`, says.
    fn update(&self, table: &str, stage: &str, on: &str, set: &[(String, String)]) -> String;

    /// Removes the rows of `table`, called `t`, that `stage`, called `s`, has.
    fn delete(&self, table: &str, stage: &str, on: &str) -> String;

    /// Goes before the values of a column that numbers itself.
    fn overriding(&self) -> &'static str {
        ""
    }

    /// Lets the numbers of a column go on after the highest one there is. They
    /// never go back. `None` if they do so by themselves.
    fn number_on(&self, _table: &ObjectName, _column: &str) -> Option<String> {
        None
    }

    /// Stops the triggers of a table within this transaction, and what starts
    /// them again. `None` if the database can't.
    fn pause_triggers(&self, _table: &str) -> Option<(String, String)> {
        None
    }

    fn pauses_triggers(&self) -> bool {
        self.pause_triggers("").is_some()
    }

    /// For databases that check foreign keys row by row and never wait until
    /// a statement is done: stops that, and starts it again. Whoever uses this
    /// checks the keys.
    fn pause_keys(&self) -> Option<(&'static str, &'static str)> {
        None
    }

    /// For databases that only check foreign keys at the end if they are told
    /// to: does so within this transaction. The other one selects 1 if they
    /// are checked at all.
    fn defer_keys(&self) -> Option<(&'static str, &'static str)> {
        None
    }

    /// Whether a table can get foreign keys once it is there.
    fn adds_foreign_keys(&self) -> bool {
        true
    }

    /// Whether a column fills itself in although it doesn't look like it.
    fn is_numbered(&self, _table: &Relation, _column: &Column) -> bool {
        false
    }

    /// Whether only the primary key can count up, all by itself.
    fn only_numbers_key(&self) -> bool {
        false
    }

    /// How the definition of an index calls its table.
    fn index_table(&self, table: &ObjectName) -> String;

    /// The definition of an index for another table, where that needs more
    /// than another name after `ON`.
    fn index_for(&self, _definition: &str, _table: &ObjectName) -> Option<String> {
        None
    }

    /// Which program the server is, for telling apart those that share a
    /// driver.
    fn product(&self, version: &str) -> &'static str;

    /// The longest name of a table or column, in bytes or characters.
    fn fits_name(&self, name: &str) -> bool;

    /// Whether every table can have an index with the same name.
    fn has_own_index_names(&self) -> bool {
        false
    }

    /// The type of this database that holds everything that `shape` does. The
    /// labels are those of an enum.
    fn type_for(&self, shape: &Shape, labels: &[String], role: Role) -> MappedType;

    /// What a default means, if that is something every database has.
    fn read_default(&self, default: &str) -> Option<KnownDefault>;

    /// Writes a default for a column. A [`KnownDefault::Value`] fits it
    /// already.
    fn write_default(
        &self,
        default: &KnownDefault,
        type_name: &str,
        shape: &Shape,
    ) -> Option<String>;

    /// What a new table needs besides its columns, for text in any language.
    fn table_options(&self) -> Vec<String> {
        Vec::new()
    }

    /// Lists the names of all collations of the server.
    fn collations(&self) -> &'static str;

    /// The closest collation that every server has.
    fn common_collation(&self, _name: &str) -> Option<String> {
        None
    }
}
