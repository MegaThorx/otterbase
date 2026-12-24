//! The arguments, and the jobs they stand for.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

const EXAMPLES: &str = "\
Examples:
  otterbase shop.db
  otterbase connections
  otterbase run -c Shop -e 'select * from orders limit 10'
  otterbase run -c Shop report.sql --format json -o report.json
  otterbase export -c Shop public.orders -o orders.csv.gz
  otterbase export -c Shop --query 'select * from orders where paid' -o paid.xlsx
  otterbase import -c Shop orders.csv public.orders --on-conflict update --key id
  otterbase backup -c Shop -o shop.dump
  otterbase restore -c Test shop.dump --clean
  otterbase schedule run 'Nightly backup'
  otterbase compare -c Test --from Shop -o migration.sql
  otterbase sync -c Test --from Shop public.orders --apply
  otterbase copy -c Test --from Shop public.orders

Passwords:
  They are never taken from an argument, which other users of this computer
  could read. In this order, they come from the variable OTTERBASE_PASSWORD, from
  the system's keychain if the connection keeps them there, and from a prompt.
  Instead of a saved connection, --url or the variable OTTERBASE_URL can name one.
  Only the URL in the variable may hold a password. The connection of --from has
  the variables OTTERBASE_FROM_PASSWORD and OTTERBASE_FROM_URL.

Exit codes:
  0  Everything worked
  1  The database refused something
  2  The arguments make no sense
  3  The server can't be reached, or it didn't let us in
  4  Refused to protect a read-only, staging, or production connection
  5  A file can't be read or written
  6  The rows or values don't fit
  7  Another program, such as pg_dump or mysqldump, is missing or failed
  8  It worked, but some rows or objects were left out
  9  The keychain is locked, or doesn't have the password
  10  The scheduled job is running already
  130  Cancelled";

/// Works with databases without opening a window.
///
/// Without any arguments, the window opens. With the paths or URLs of databases
/// it opens those.
#[derive(Debug, Parser)]
#[command(name = "otterbase", version, after_help = EXAMPLES, max_term_width = 100)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Says nothing but errors
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Whether to show how far it is, on standard error
    #[arg(
        long,
        global = true,
        value_enum,
        value_name = "WHEN",
        default_value = "auto"
    )]
    pub progress: When,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum When {
    /// In a terminal
    Auto,
    Always,
    Never,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Lists the saved connections
    #[command(after_help = "Example:\n  otterbase connections --json")]
    Connections {
        /// Writes JSON, for other programs
        #[arg(long)]
        json: bool,
    },
    /// Runs SQL and writes what it returns
    Run(RunArgs),
    /// Writes tables or the result of a query to files
    Export(ExportArgs),
    /// Reads rows from a CSV, Excel, JSON, or XML file into a table
    Import(ImportArgs),
    /// Backs up a database with pg_dump or mysqldump, and SQLite by itself
    Backup(BackupArgs),
    /// Restores a backup
    Restore(RestoreArgs),
    /// Fills a table with made-up rows
    Generate(GenerateArgs),
    /// Compares schemas, and can make them the same
    Compare(CompareArgs),
    /// Compares the rows of tables, and can make them the same
    Sync(SyncArgs),
    /// Copies tables from another database, also of another kind
    Copy(CopyArgs),
    /// Saves the definitions of a database to a file, for comparing them later
    Snapshot(SnapshotArgs),
    /// Runs a job from a JSON file, as --save-job writes it
    #[command(
        after_help = "Example:\n  otterbase export -c Shop orders -o orders.csv --save-job \
                            nightly.json\n  otterbase job -c Shop nightly.json"
    )]
    Job {
        #[command(flatten)]
        connection: ConnectionArgs,
        /// The file with the job
        file: PathBuf,
    },
    /// Lists and runs the scheduled jobs that were made in the window
    #[command(
        after_help = "Examples:\n  otterbase schedule list\n  otterbase schedule run 'Nightly backup'"
    )]
    Schedule {
        #[command(subcommand)]
        command: ScheduleCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ScheduleCommand {
    /// Shows when each job runs next, and how it went last
    List {
        /// Writes JSON, for other programs
        #[arg(long)]
        json: bool,
    },
    /// Tells the system again when to start each job, for example after the
    /// program was moved
    Sync,
    /// Runs a job now. It never asks for anything
    Run {
        /// The name of the job, or its id
        job: String,
        /// The system started it at its time
        #[arg(long, hide = true)]
        by_timer: bool,
        /// The data folder, for systems that start it without variables
        #[arg(long, hide = true)]
        data: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
pub struct ConnectionArgs {
    /// The name of a saved connection, or its id
    #[arg(short, long, value_name = "NAME", conflicts_with = "url")]
    pub connection: Option<String>,

    /// A database URL without a password
    #[arg(long)]
    pub url: Option<String>,

    /// Allows changes on a connection marked as production
    #[arg(long)]
    pub allow_production: bool,

    /// Allows removing things on a connection marked as production or staging
    #[arg(long)]
    pub allow_destructive: bool,

    /// Writes the job to a file instead of running it
    #[arg(long, value_name = "FILE")]
    pub save_job: Option<PathBuf>,
}

/// The side that is only read.
#[derive(Debug, Args)]
pub struct FromArgs {
    /// The saved connection to read from. It is never changed
    #[arg(long, value_name = "NAME", conflicts_with = "from_url")]
    pub from: Option<String>,

    /// Its database URL instead, without a password
    #[arg(long, value_name = "URL")]
    pub from_url: Option<String>,
}

#[derive(Debug, Args)]
#[command(
    after_help = "The connection of -c is the one that changes, but only with --apply.\n\n\
                  Examples:\n  otterbase compare -c Test --from Shop\n  \
                  otterbase compare -c Shop --script schema.sql --schema public -o migration.sql\n  \
                  otterbase compare -c Test --snapshot shop.json.gz --apply --drop"
)]
pub struct CompareArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    #[command(flatten)]
    pub from: FromArgs,

    /// A file from “otterbase snapshot” to compare with
    #[arg(long, value_name = "FILE", conflicts_with_all = ["from", "from_url", "script"])]
    pub snapshot: Option<PathBuf>,

    /// A file with SQL to compare with. It is tried out in a new database,
    /// which is dropped again
    #[arg(long, value_name = "FILE", conflicts_with_all = ["from", "from_url"])]
    pub script: Option<PathBuf>,

    /// Only this schema. If it is called something else on the other side,
    /// HERE=THERE. Without it all are meant, and for MySQL the databases of the
    /// two connections
    #[arg(long, value_name = "SCHEMA")]
    pub schema: Vec<String>,

    /// Writes a script that makes the changes
    #[arg(short, long, value_name = "FILE", conflicts_with = "apply")]
    pub output: Option<PathBuf>,

    /// Replaces the file if it exists
    #[arg(long)]
    pub overwrite: bool,

    /// Makes the changes
    #[arg(long)]
    pub apply: bool,

    /// Also drops what the other side doesn't have
    #[arg(long)]
    pub drop: bool,

    /// Goes on even if rows or values are lost
    #[arg(long)]
    pub lose_data: bool,
}

#[derive(Debug, Args)]
#[command(
    after_help = "The connection of -c is the one that changes, but only with --apply.\n\n\
                  Examples:\n  otterbase sync -c Test --from Shop public.orders\n  \
                  otterbase sync -c Test --from Shop public.orders=sales.orders --apply --delete"
)]
pub struct SyncArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    #[command(flatten)]
    pub from: FromArgs,

    /// The tables, as schema.table. If one is called something else on the
    /// other side, HERE=THERE
    #[arg(required = true)]
    pub tables: Vec<String>,

    /// The columns that find a row, instead of the primary key
    #[arg(long, value_delimiter = ',', value_name = "COLUMNS")]
    pub key: Vec<String>,

    /// Columns to leave out
    #[arg(long, value_delimiter = ',', value_name = "COLUMNS")]
    pub without: Vec<String>,

    /// Writes a script that makes the changes
    #[arg(short, long, value_name = "FILE", conflicts_with = "apply")]
    pub output: Option<PathBuf>,

    /// Replaces the file if it exists
    #[arg(long)]
    pub overwrite: bool,

    /// Makes the changes, all or none
    #[arg(long)]
    pub apply: bool,

    /// Doesn't add rows that are missing
    #[arg(long)]
    pub no_insert: bool,

    /// Doesn't change rows that are different
    #[arg(long)]
    pub no_update: bool,

    /// Deletes rows that the other side doesn't have
    #[arg(long)]
    pub delete: bool,

    /// Lets deleted rows take rows of other tables along
    #[arg(long, requires = "delete")]
    pub cascade: bool,

    /// Keeps triggers from running, which only PostgreSQL can
    #[arg(long)]
    pub without_triggers: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum IfTable {
    /// Copies nothing
    Fail,
    /// Adds the rows
    Append,
    /// Deletes the rows that are there
    Empty,
    /// Drops the table and makes it anew
    Replace,
}

#[derive(Debug, Args)]
#[command(after_help = "Views and routines aren't translated.\n\nExamples:\n  \
                  otterbase copy -c Test --from Shop public.orders --dry-run\n  \
                  otterbase copy -c Test --from Shop public.orders public.items \
                  --to-schema copy --if-exists replace")]
pub struct CopyArgs {
    /// Where the tables go
    #[command(flatten)]
    pub connection: ConnectionArgs,

    #[command(flatten)]
    pub from: FromArgs,

    /// The tables, as schema.table. To give one another name, THERE=HERE
    #[arg(required = true)]
    pub tables: Vec<String>,

    /// The schema or database that the tables go to. An SQLite file is “main”
    #[arg(long, value_name = "SCHEMA")]
    pub to_schema: Option<String>,

    /// What to do if a table is there already
    #[arg(long, value_enum, default_value = "fail")]
    pub if_exists: IfTable,

    /// Another type for a column of a single table
    #[arg(long = "type", value_name = "COLUMN=TYPE")]
    pub types: Vec<String>,

    /// Columns to leave out
    #[arg(long, value_delimiter = ',', value_name = "COLUMNS")]
    pub without: Vec<String>,

    /// Leaves out rows with values that don't fit, and says which
    #[arg(long)]
    pub skip_errors: bool,

    /// Leaves out the indexes
    #[arg(long)]
    pub no_indexes: bool,

    /// Leaves out the foreign keys
    #[arg(long)]
    pub no_foreign_keys: bool,

    /// Leaves out the comments
    #[arg(long)]
    pub no_comments: bool,

    /// Doesn't compare the rows again afterwards
    #[arg(long)]
    pub no_verify: bool,

    /// Only shows what would run, and what can't be carried over
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct SnapshotArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    /// The file. With .gz or .zst at the end, it is compressed
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,

    /// Replaces the file if it exists
    #[arg(long)]
    pub overwrite: bool,

    /// Only this schema. Without it all are meant, and for MySQL the database
    /// of the connection
    #[arg(long)]
    pub schema: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Csv,
    Tsv,
    Json,
    /// One object in each line
    Jsonl,
    /// INSERT statements
    Sql,
    /// Excel
    Xlsx,
}

#[derive(Debug, Args)]
pub struct CsvArgs {
    /// Between the columns of CSV; “tab” works too
    #[arg(long, value_name = "CHARACTER", value_parser = character)]
    pub delimiter: Option<char>,

    /// What stands for NULL in CSV
    #[arg(long, value_name = "TEXT")]
    pub null: Option<String>,

    /// The first row of CSV and Excel isn't the names of the columns
    #[arg(long)]
    pub no_header: bool,
}

fn character(text: &str) -> Result<char, String> {
    let mut chars = text.chars();
    match (text, chars.next(), chars.next()) {
        ("tab" | "\\t", ..) => Ok('\t'),
        (_, Some(one), None) => Ok(one),
        _ => Err("must be a single character".into()),
    }
}

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  otterbase run -c Shop -e 'select 1'\n  otterbase run -c Shop \
                        migrate.sql --transaction\n  echo 'select 1' | otterbase run -c Shop -"
)]
pub struct RunArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    /// A file with SQL, or - for standard input
    #[arg(required_unless_present = "sql", conflicts_with = "sql")]
    pub file: Option<PathBuf>,

    /// The SQL itself
    #[arg(short = 'e', long = "execute", value_name = "SQL")]
    pub sql: Option<String>,

    /// Everything or nothing
    #[arg(long)]
    pub transaction: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct OutputArgs {
    /// Where to write. Without it, to standard output
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// By default what the name of the file says, or CSV
    #[arg(short, long, value_enum)]
    pub format: Option<Format>,

    /// Replaces a file that exists
    #[arg(long)]
    pub overwrite: bool,

    #[command(flatten)]
    pub csv: CsvArgs,
}

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  otterbase export -c Shop public.orders > orders.csv\n  \
                        otterbase export -c Shop orders customers -o shop.xlsx\n  otterbase export \
                        -c Shop orders customers --format csv -o folder\n  otterbase export -c \
                        Shop orders --definitions -o orders.sql.zst"
)]
pub struct ExportArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    /// Tables, as schema.table. Without a schema, “public” is meant, for MySQL
    /// the database of the connection, and for SQLite “main”
    #[arg(required_unless_present = "query", conflicts_with = "query")]
    pub tables: Vec<String>,

    /// Exports what this returns instead
    #[arg(long, value_name = "SQL")]
    pub query: Option<String>,

    /// Only these columns, for a single table
    #[arg(long, value_delimiter = ',', value_name = "NAMES")]
    pub columns: Vec<String>,

    /// For SQL: creates the tables too
    #[arg(long)]
    pub definitions: bool,

    /// For SQL: rows in each INSERT
    #[arg(long, value_name = "NUMBER", default_value_t = 100)]
    pub batch: usize,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnConflict {
    /// Stops, and takes everything back
    Fail,
    /// Leaves the row that is there
    Skip,
    /// Changes the row that is there. Needs --key
    Update,
}

#[derive(Debug, Args)]
#[command(
    after_help = "How the file is written is found out by looking at it: its encoding, \
                        separator, header, and how numbers and dates look.\n\nExamples:\n  \
                        otterbase import -c Test orders.csv orders\n  otterbase import -c Test \
                        orders.csv orders --create --primary-key id\n  otterbase import -c Test \
                        prices.xlsx products --sheet 2025 --map 'Item no=sku' --map Price=price\n  \
                        otterbase import -c Test big.csv log --skip-errors --rejects bad.csv"
)]
pub struct ImportArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    pub file: PathBuf,

    /// The table, as schema.table
    pub table: String,

    /// Creates the table, with types that fit the values
    #[arg(long)]
    pub create: bool,

    /// For --create
    #[arg(
        long,
        value_delimiter = ',',
        value_name = "COLUMNS",
        requires = "create"
    )]
    pub primary_key: Vec<String>,

    /// Which column of the file goes where. Without any, equal names do
    #[arg(long, value_name = "FROM=TO")]
    pub map: Vec<String>,

    /// Empties the table first
    #[arg(long)]
    pub truncate: bool,

    /// What happens to rows that are there already
    #[arg(long, value_enum, default_value = "fail")]
    pub on_conflict: OnConflict,

    /// The columns that find a row
    #[arg(long, value_delimiter = ',', value_name = "COLUMNS")]
    pub key: Vec<String>,

    /// Keeps each part as soon as it is there, instead of everything or nothing
    #[arg(long)]
    pub in_batches: bool,

    /// Leaves out rows that don't fit
    #[arg(long)]
    pub skip_errors: bool,

    /// Gives up after so many
    #[arg(long, value_name = "NUMBER", requires = "skip_errors")]
    pub max_errors: Option<u64>,

    /// A file for the rows that don't fit
    #[arg(long, value_name = "FILE", requires = "skip_errors")]
    pub rejects: Option<PathBuf>,

    /// For Excel: the name of the sheet
    #[arg(long, value_name = "NAME")]
    pub sheet: Option<String>,

    /// For XML: the element of a row, as a/b
    #[arg(long, value_name = "PATH")]
    pub row: Option<String>,

    /// For CSV, such as windows-1252
    #[arg(long, value_name = "NAME")]
    pub encoding: Option<String>,

    #[command(flatten)]
    pub csv: CsvArgs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BackupKind {
    /// One compressed file, from which parts can be restored
    Custom,
    /// A folder, which several jobs can write
    Directory,
    Tar,
    /// Statements
    Sql,
}

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  otterbase backup -c Shop -o shop.dump\n  otterbase backup -c \
                        Shop -o shop --format directory --jobs 4\n  otterbase backup -c Shop -o \
                        shop.sql --schema public --definitions-only"
)]
pub struct BackupArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    /// The file, or the folder for that format
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,

    /// By default SQL for names with .sql and for MySQL, otherwise custom,
    /// which for SQLite is a copy of the database
    #[arg(short, long, value_enum)]
    pub format: Option<BackupKind>,

    /// Replaces a backup that exists
    #[arg(long)]
    pub overwrite: bool,

    /// Only this schema, or for MySQL this database. Can be repeated
    #[arg(short = 'n', long, value_name = "NAME")]
    pub schema: Vec<String>,

    /// Leaves this schema out. Can be repeated
    #[arg(short = 'N', long, value_name = "NAME")]
    pub exclude_schema: Vec<String>,

    /// Only this table. Can be repeated
    #[arg(short, long, value_name = "TABLE")]
    pub table: Vec<String>,

    /// Leaves this table out. Can be repeated
    #[arg(short = 'T', long, value_name = "TABLE")]
    pub exclude_table: Vec<String>,

    /// Leaves out the rows of this table. Can be repeated
    #[arg(long, value_name = "TABLE")]
    pub exclude_rows: Vec<String>,

    #[command(flatten)]
    pub parts: PartArgs,

    /// For SQL: removes what is there first
    #[arg(long)]
    pub clean: bool,

    /// For SQL: creates the database as well
    #[arg(long)]
    pub create: bool,

    /// For SQL: INSERT statements, which work in other databases
    #[arg(long)]
    pub inserts: bool,

    /// From 0 for none to 9
    #[arg(short = 'Z', long, value_name = "LEVEL", value_parser = clap::value_parser!(u8).range(0..=9))]
    pub compress: Option<u8>,
}

#[derive(Debug, Args)]
pub struct PartArgs {
    /// Everything but rows
    #[arg(long, conflicts_with = "rows_only")]
    pub definitions_only: bool,

    /// Nothing but rows
    #[arg(long)]
    pub rows_only: bool,

    /// Leaves out who owns what, for MySQL who views and routines run as
    #[arg(long)]
    pub no_owner: bool,

    /// Leaves out who may do what
    #[arg(long)]
    pub no_privileges: bool,

    /// Tables that are worked on at the same time
    #[arg(short, long, value_name = "NUMBER", default_value_t = 1)]
    pub jobs: u32,

    /// The folder with pg_dump and pg_restore, or with mysqldump and mysql, if
    /// they aren't found
    #[arg(long, value_name = "FOLDER")]
    pub programs: Option<PathBuf>,
}

#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  otterbase restore shop.dump --list\n  otterbase restore -c \
                        Test shop.dump --clean\n  otterbase restore -c Test shop.dump --table \
                        orders --rows-only"
)]
pub struct RestoreArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    pub file: PathBuf,

    /// Shows what is in the backup, and restores nothing
    #[arg(long)]
    pub list: bool,

    /// Only the objects with these numbers, as --list shows them
    #[arg(long, value_delimiter = ',', value_name = "NUMBERS")]
    pub items: Vec<i32>,

    /// Only this table with its rows. Can be repeated
    #[arg(short, long, value_name = "TABLE", conflicts_with = "items")]
    pub table: Vec<String>,

    /// Removes what is there first. A copy of an SQLite database needs this
    /// to take the place of one that isn't empty
    #[arg(long)]
    pub clean: bool,

    /// Goes on after an error, instead of taking everything back. MySQL
    /// can't do that and stops there
    #[arg(long)]
    pub skip_errors: bool,

    /// Keeps triggers from running. Only superusers can
    #[arg(long)]
    pub disable_triggers: bool,

    #[command(flatten)]
    pub parts: PartArgs,
}

#[derive(Debug, Args)]
#[command(
    after_help = "What fits each column is chosen by its name, type, and constraints. To \
                        choose yourself, use --save-job, change the file, and run it with \
                        “otterbase job”.\n\nExample:\n  otterbase generate -c Test customers \
                        --rows 1000 --seed 7"
)]
pub struct GenerateArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,

    /// The table, as schema.table
    pub table: String,

    #[arg(short, long, default_value_t = 1000)]
    pub rows: u64,

    /// The same number makes the same rows
    #[arg(long, default_value_t = 1)]
    pub seed: u64,

    /// Empties the table first
    #[arg(long)]
    pub truncate: bool,

    /// Writes the rows as CSV to standard output instead
    #[arg(long)]
    pub preview: bool,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    #[test]
    fn the_arguments_are_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn separators() {
        assert_eq!(character("tab"), Ok('\t'));
        assert_eq!(character(";"), Ok(';'));
        assert!(character("ab").is_err());
    }
}
