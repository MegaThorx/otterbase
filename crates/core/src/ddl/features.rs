/// What a database has beyond what all of them have, for whoever offers to
/// design it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Features {
    /// A server holds databases, and those hold schemas. Otherwise they are the
    /// same thing.
    pub databases: bool,
    /// Every object belongs to a role.
    pub owners: bool,
    /// Names of columns, keys, and routines that only differ in upper and lower
    /// case are different, and routines can share one if their arguments differ.
    pub exact_names: bool,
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
    /// Schemas can be created and dropped, and tables go from one to another.
    pub schemas: bool,
    /// Emptying a table deletes row by row, so that triggers run.
    pub empties_by_delete: bool,
    /// Functions and procedures.
    pub routines: bool,
    /// Indexes can carry columns that they don't sort by.
    pub included_columns: bool,
    /// Foreign keys can wait for the end of a transaction.
    pub deferrable_foreign_keys: bool,
    /// Keys and checks can go without a name for good.
    pub unnamed_constraints: bool,
    /// The usual type for a key that is a number.
    pub key_type: &'static str,
    /// Columns don't need a type.
    pub untyped_columns: bool,
    /// Words in [`Relation::options`](crate::catalog::Relation::options) that a
    /// table either has or hasn't, each with what it means.
    pub table_options: &'static [(&'static str, &'static str)],
    /// Columns of views have defaults and comments of their own, instead of those
    /// of the tables.
    pub view_columns: bool,
    /// Routines of the same name can stand side by side if they take different
    /// arguments.
    pub overloads: bool,
    /// No two tables of a schema can have foreign keys or checks of the same
    /// name.
    pub shared_key_names: bool,
    /// Tables have an engine.
    pub engines: &'static [&'static str],
    /// Types of sequences, if there are any, and the largest number of one.
    pub sequences: &'static [&'static str],
    pub largest_number: i64,
    /// What to suggest.
    pub defaults: &'static [&'static str],
    pub collations: &'static [&'static str],
}
