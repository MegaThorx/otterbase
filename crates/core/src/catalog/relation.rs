use serde::{Deserialize, Serialize};

use super::ObjectName;
use crate::TypeCategory;

/// Anything with columns that can be selected from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Relation {
    /// The server's number for it, 0 if it has none.
    pub id: u32,
    pub name: String,
    pub kind: RelationKind,
    pub owner: String,
    pub comment: Option<String>,
    /// In the order of the table.
    pub columns: Vec<Column>,
    pub constraints: Vec<Constraint>,
    pub foreign_keys: Vec<ForeignKey>,
    pub indexes: Vec<Index>,
    pub triggers: Vec<Trigger>,
    pub policies: Vec<Policy>,
    /// Policies apply to this table.
    pub row_security: bool,
    /// How the table is divided, such as `RANGE (created)`.
    pub partition_key: Option<String>,
    pub partition_of: Option<Partition>,
    /// The server's guess, which can be old. `None` if it never counted.
    pub estimated_rows: Option<u64>,
    /// The space its rows take, and that of its indexes, if the server tells
    /// along with the rest.
    pub data_bytes: Option<u64>,
    pub index_bytes: Option<u64>,
    /// The query of a view, if definitions were asked for.
    pub definition: Option<String>,
}

impl Relation {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.name == name)
    }

    pub fn column_by_number(&self, number: i16) -> Option<&Column> {
        self.columns.iter().find(|column| column.number == number)
    }

    pub fn primary_key(&self) -> Option<&Constraint> {
        self.constraints
            .iter()
            .find(|constraint| constraint.kind == ConstraintKind::PrimaryKey)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelationKind {
    #[default]
    Table,
    PartitionedTable,
    View,
    MaterializedView,
    ForeignTable,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Column {
    pub name: String,
    /// Stays the same when other columns are dropped, so it can have gaps.
    pub number: i16,
    /// As it would be written in SQL, such as `numeric(10,2)`.
    pub type_name: String,
    pub type_id: u32,
    pub category: TypeCategory,
    pub nullable: bool,
    pub default: Option<String>,
    pub generated: Generated,
    /// Only set if it differs from the default of the type.
    pub collation: Option<String>,
    pub comment: Option<String>,
}

/// Whether the database fills in a column itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Generated {
    #[default]
    No,
    /// A number that counts up and can't be set.
    IdentityAlways,
    /// A number that counts up unless a value is given.
    IdentityByDefault,
    /// Computed from this expression when the row is written.
    Stored(String),
    /// Computed from this expression when the row is read.
    Virtual(String),
}

/// Any constraint but a foreign key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Constraint {
    pub name: String,
    pub kind: ConstraintKind,
    pub columns: Vec<String>,
    /// As it would be written in SQL, such as `CHECK (a > 0)`.
    pub definition: String,
    pub deferrable: bool,
    pub initially_deferred: bool,
    /// False if existing rows were never checked.
    pub validated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConstraintKind {
    PrimaryKey,
    Unique,
    #[default]
    Check,
    Exclusion,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub references: ObjectName,
    /// In the order of `columns`.
    pub referenced_columns: Vec<String>,
    pub on_update: ForeignKeyAction,
    pub on_delete: ForeignKeyAction,
    pub definition: String,
    pub deferrable: bool,
    pub initially_deferred: bool,
    pub validated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ForeignKeyAction {
    #[default]
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Index {
    pub id: u32,
    pub name: String,
    /// Such as `btree`.
    pub method: String,
    pub unique: bool,
    /// Belongs to the primary key.
    pub primary: bool,
    /// False while it is being built, or if that failed.
    pub valid: bool,
    /// `None` stands for an expression, which `definition` spells out.
    pub columns: Vec<Option<String>>,
    /// Columns that are only stored along.
    pub included: Vec<String>,
    /// The whole `CREATE INDEX` statement.
    pub definition: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trigger {
    pub name: String,
    pub enabled: bool,
    pub function: ObjectName,
    /// The whole `CREATE TRIGGER` statement.
    pub definition: String,
}

/// A rule about which rows a role may see or change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub name: String,
    /// Such as `SELECT`, or `ALL`.
    pub command: String,
    pub permissive: bool,
    pub roles: Vec<String>,
    /// Which rows it lets through.
    pub using: Option<String>,
    /// Which new rows it accepts.
    pub check: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partition {
    pub parent: ObjectName,
    /// Such as `FOR VALUES FROM (1) TO (10)`.
    pub bound: String,
}
