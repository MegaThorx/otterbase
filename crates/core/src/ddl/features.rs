/// What a database has beyond what all of them have, for whoever offers to
/// design it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Features {
    /// A server holds databases, and those hold schemas. Otherwise they are the
    /// same thing.
    pub databases: bool,
    /// Every object belongs to a role.
    pub owners: bool,
    /// Something can be dropped with all that needs it.
    pub cascade: bool,
    pub materialized_views: bool,
    /// Triggers call a function rather than having statements of their own.
    pub trigger_functions: bool,
    pub rules: bool,
    pub policies: bool,
    pub events: bool,
    /// Enums, domains, and the like as objects of their own.
    pub types: bool,
    pub extensions: bool,
    /// Partitions are tables of their own.
    pub partition_tables: bool,
    /// Constraints can wait for the end of a transaction, or leave out the rows
    /// that are there, and have comments.
    pub deferrable: bool,
    pub exclusions: bool,
    /// Checks can be switched off.
    pub idle_checks: bool,
    /// A unique key is more than a unique index.
    pub unique_constraints: bool,
    /// Indexes can leave out rows and carry other columns.
    pub partial_indexes: bool,
    /// Indexes can be built without stopping others.
    pub concurrent_indexes: bool,
    /// Indexes can be kept up to date without being used.
    pub idle_indexes: bool,
    /// Columns that are numbered do so with a sequence of their own.
    pub identity: bool,
    /// Columns can go to another place.
    pub column_order: bool,
    /// Columns can be left out of `SELECT *`.
    pub hidden_columns: bool,
    /// A primary key alone doesn't keep its columns from being NULL.
    pub nullable_keys: bool,
    /// The usual type for a key that is a number.
    pub key_type: &'static str,
    /// Columns don't need a type.
    pub untyped_columns: bool,
    /// Words in [`Relation::options`](crate::catalog::Relation::options) that a
    /// table either has or hasn't, each with what it means.
    pub table_options: &'static [(&'static str, &'static str)],
    /// Tables have an engine.
    pub engines: &'static [&'static str],
    /// Types of sequences, if there are any, and the largest number of one.
    pub sequences: &'static [&'static str],
    pub largest_number: i64,
    /// What to suggest.
    pub defaults: &'static [&'static str],
    pub collations: &'static [&'static str],
}
