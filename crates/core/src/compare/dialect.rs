//! What reading and changing rows side by side needs to know about a database.

use super::value::{Meaning, Shape};
use crate::{TypeCategory, catalog::ObjectName};

/// Names are quoted already, unless they are an [`ObjectName`].
pub trait RowDialect: Send + Sync {
    /// What a column of this type can hold.
    fn shape(&self, type_name: &str, category: TypeCategory) -> Shape;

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

    /// For databases that check foreign keys row by row and never wait until
    /// a statement is done: stops that, and starts it again. Whoever uses this
    /// checks the keys.
    fn pause_keys(&self) -> Option<(&'static str, &'static str)> {
        None
    }
}
