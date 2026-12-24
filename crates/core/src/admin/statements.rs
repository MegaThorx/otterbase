/// Which statements to list, and in which order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementsQuery {
    pub order: StatementOrder,
    pub limit: usize,
    /// Only those of the database we are connected to.
    pub this_database: bool,
}

/// The largest come first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum StatementOrder {
    #[default]
    TotalTime,
    MeanTime,
    MaxTime,
    Calls,
    Rows,
    BlocksRead,
    TempBlocks,
    /// Rows it looked at, to find those it returned.
    RowsRead,
    /// Runs that had to read a whole table.
    WithoutIndex,
    /// Temporary tables that didn't fit into memory.
    DiskTables,
}

/// What a server remembers about the statements it ran.
#[derive(Debug, Clone, PartialEq)]
pub enum Statements {
    Ready {
        statements: Vec<StatementStats>,
        /// Where the functions are, for
        /// [`reset_statements`](super::Administration::reset_statements).
        schema: String,
        /// Of all statements, also those not listed, in milliseconds.
        total_time: f64,
        /// Since when it counts, as the server wrote it.
        since: Option<String>,
        can_reset: bool,
        /// The text of some statements is hidden from this user.
        hidden: Option<String>,
    },
    /// It has to be turned on first.
    Off(TurnOn),
}

/// How to turn something on, step by step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOn {
    pub why: String,
    pub steps: Vec<TurnOnStep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOnStep {
    pub text: String,
    /// SQL, or a line for a configuration file.
    pub code: Option<String>,
    /// The code can be run right here.
    pub is_sql: bool,
}

/// All runs of statements that differ only in their values. Times are in
/// milliseconds, and blocks are those of the server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatementStats {
    pub id: String,
    /// With `$1` in place of values. `None` if we may not see it.
    pub sql: Option<String>,
    pub user: String,
    pub database: String,
    pub calls: f64,
    pub total_time: f64,
    pub mean_time: f64,
    pub min_time: f64,
    pub max_time: f64,
    /// `None` if the server doesn't work it out.
    pub deviation: Option<f64>,
    pub rows: f64,
    pub blocks_hit: f64,
    pub blocks_read: f64,
    pub temp_blocks: f64,
    pub rows_read: f64,
    pub without_index: f64,
    pub disk_tables: f64,
    /// One that really ran, with its values, if the server keeps one.
    pub example: Option<String>,
    /// Time spent waiting for the disk, if the server measures it.
    pub io_time: f64,
}
