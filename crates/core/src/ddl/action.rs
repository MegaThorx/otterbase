//! Things to do with an object that need no comparison.

use crate::catalog::{ObjectName, ObjectRef, Relation};

/// Get the steps from [`DdlWriter::act`](super::DdlWriter::act).
#[derive(Debug, Clone)]
pub enum Action<'a> {
    /// `cascade` takes everything along that needs the object.
    Drop {
        object: &'a ObjectRef,
        cascade: bool,
    },
    /// `force` ends the sessions of others in it.
    DropDatabase {
        name: &'a str,
        force: bool,
    },
    Truncate {
        table: &'a ObjectName,
        /// Its sequences start again.
        restart: bool,
        /// Also empties the tables that refer to it.
        cascade: bool,
    },
    CreateSchema {
        name: &'a str,
        /// Empty for the user who runs it, as with the other optional names.
        owner: &'a str,
    },
    CreateDatabase {
        name: &'a str,
        owner: &'a str,
        template: &'a str,
        encoding: &'a str,
    },
    RenameDatabase {
        name: &'a str,
        to: &'a str,
    },
    OwnDatabase {
        name: &'a str,
        owner: &'a str,
    },
    CommentDatabase {
        name: &'a str,
        comment: &'a str,
    },
    /// A table with the same columns, keys, and indexes.
    CopyTable {
        table: &'a ObjectName,
        relation: &'a Relation,
        to: &'a ObjectName,
        rows: bool,
    },
    CreatePartition {
        parent: &'a ObjectName,
        name: &'a ObjectName,
        bound: &'a Bound,
        /// How this one is divided in turn, such as `LIST (country)`.
        divided: &'a str,
    },
    AttachPartition {
        parent: &'a ObjectName,
        name: &'a ObjectName,
        bound: &'a Bound,
    },
    DetachPartition {
        parent: &'a ObjectName,
        name: &'a ObjectName,
        /// Without stopping others, but not in a transaction.
        concurrently: bool,
    },
    InstallExtension {
        name: &'a str,
        schema: &'a str,
        version: &'a str,
        /// Also the extensions it needs.
        cascade: bool,
    },
    UpdateExtension {
        name: &'a str,
        /// Empty for the newest.
        version: &'a str,
    },
    /// Runs the query of a materialized view again.
    Refresh {
        view: &'a ObjectName,
        /// Others can go on reading, which needs a unique index.
        concurrently: bool,
    },
}

/// Which rows a partition holds. The values are SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    /// From this one on, up to but without the other.
    Range {
        from: String,
        to: String,
    },
    /// Exactly these, separated by commas.
    List(String),
    Hash {
        modulus: u32,
        remainder: u32,
    },
    /// What fits nowhere else.
    Default,
}
