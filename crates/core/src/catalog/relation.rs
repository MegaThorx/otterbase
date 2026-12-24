use serde::{Deserialize, Serialize};

use super::{ObjectName, ObjectRef, Privileges};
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
    /// The whole `PARTITION BY` clause, where partitions are no tables of their
    /// own.
    pub partitions: Option<String>,
    /// The server's guess, which can be old. `None` if it never counted.
    pub estimated_rows: Option<u64>,
    /// The query of a view, if definitions were asked for.
    pub definition: Option<String>,
    /// The whole statement that created it, for databases that keep nothing
    /// else, if definitions were asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Its rows don't survive a crash.
    pub unlogged: bool,
    /// Policies apply to the owner as well.
    pub force_row_security: bool,
    pub replica_identity: ReplicaIdentity,
    /// The tables it takes columns from, in their order. The table a
    /// partition belongs to is in `partition_of` instead.
    pub inherits: Vec<ObjectName>,
    /// Storage parameters, such as `fillfactor=70`, or `engine=InnoDB`.
    pub options: Vec<String>,
    /// Only set if it isn't the default one of the database.
    pub tablespace: Option<String>,
    /// Only set if it isn't the usual one.
    pub access_method: Option<String>,
    /// The type a typed table is made of.
    pub of_type: Option<String>,
    /// A materialized view that was never filled.
    pub unpopulated: bool,
    /// Where the rows of a foreign table are.
    pub foreign: Option<Foreign>,
    pub rules: Vec<Rule>,
    pub statistics: Vec<Statistics>,
    pub privileges: Privileges,
    /// The extension it came with.
    pub extension: Option<String>,
    /// What has to exist before it, if definitions were asked for.
    pub depends_on: Vec<ObjectRef>,
}

/// How replication tells rows apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReplicaIdentity {
    /// By the primary key.
    #[default]
    Default,
    Nothing,
    Full,
    Index(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Foreign {
    pub server: String,
    /// Such as `table_name=orders`.
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub name: String,
    pub mode: Firing,
    /// The whole `CREATE RULE` statement.
    pub definition: String,
    pub comment: Option<String>,
}

/// Statistics about several columns together.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Statistics {
    pub name: ObjectName,
    /// The whole `CREATE STATISTICS` statement.
    pub definition: String,
    pub comment: Option<String>,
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
    /// Comes from a parent table and isn't declared here.
    pub inherited: bool,
    /// How the database keeps the rule that it can't be null, if the server
    /// says.
    pub not_null: Option<NotNull>,
    /// Only set if it differs from what is usual for the type.
    pub storage: Option<String>,
    pub compression: Option<String>,
    /// How closely the server looks at the values, if somebody set it.
    pub statistics: Option<i32>,
    /// Such as `n_distinct=-1`.
    pub options: Vec<String>,
    /// What a foreign table passes on, such as `column_name=id`.
    pub foreign_options: Vec<String>,
    pub privileges: Privileges,
}

/// A constraint that a column isn't null.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotNull {
    pub name: String,
    /// Tables that inherit from this one don't get it.
    pub no_inherit: bool,
    /// Some rows may still hold a null.
    pub not_validated: bool,
    /// Comes from a parent table and isn't declared here.
    pub inherited: bool,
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
    /// The database doesn't have this name, it only tells it from others here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unnamed: bool,
    pub kind: ConstraintKind,
    pub columns: Vec<String>,
    /// As it would be written in SQL, such as `CHECK (a > 0)`.
    pub definition: String,
    pub deferrable: bool,
    pub initially_deferred: bool,
    /// False if existing rows were never checked.
    pub validated: bool,
    /// Comes from a parent table and isn't declared here.
    pub inherited: bool,
    pub comment: Option<String>,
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
    /// The database doesn't have this name, it only tells it from others here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unnamed: bool,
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
    /// Comes from a parent table and isn't declared here.
    pub inherited: bool,
    pub comment: Option<String>,
    /// Only known to Otterbase, see [`VirtualKey`](super::VirtualKey). Never
    /// set in what a server says.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_virtual: bool,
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
    /// Belongs to the constraint of the same name.
    pub constraint: bool,
    /// Part of an index of the parent table.
    pub inherited: bool,
    /// The table was last sorted by it.
    pub clustered: bool,
    /// Storage parameters, such as `fillfactor=70`.
    pub options: Vec<String>,
    /// Only set if it isn't the default one of the database.
    pub tablespace: Option<String>,
    pub comment: Option<String>,
    /// What `columns` leaves out, in the same order.
    pub keys: Vec<IndexKey>,
    /// Only rows that fulfill it are in the index.
    pub predicate: Option<String>,
    /// Two NULLs count as the same.
    pub nulls_not_distinct: bool,
}

/// One of the things an index is sorted by.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexKey {
    /// The name of a column as SQL, or an expression.
    pub expression: String,
    /// Only set if it differs from that of the column.
    pub collation: Option<String>,
    /// Only set if it isn't the default one of the type.
    pub operator_class: Option<String>,
    pub descending: bool,
    pub nulls_first: bool,
}

/// When a trigger or rule applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Firing {
    /// Unless the session applies replicated changes.
    #[default]
    Origin,
    Never,
    /// Only while the session applies replicated changes.
    Replica,
    Always,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trigger {
    pub name: String,
    pub enabled: bool,
    pub function: ObjectName,
    /// The whole `CREATE TRIGGER` statement.
    pub definition: String,
    pub mode: Firing,
    /// Comes from a parent table and isn't declared here.
    pub inherited: bool,
    pub comment: Option<String>,
    /// What the session was set to when it was created, if it keeps that, such
    /// as `sql_mode=ANSI_QUOTES`.
    pub settings: Vec<String>,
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
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partition {
    pub parent: ObjectName,
    /// Such as `FOR VALUES FROM (1) TO (10)`.
    pub bound: String,
}
