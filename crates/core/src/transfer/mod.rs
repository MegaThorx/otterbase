//! Work that moves many rows: export, import, backup, and test data.
//!
//! A [`Job`] is plain data that can be saved and run again by the window, the
//! command line, or a schedule. It never holds a password. [`Job::start`] runs
//! it on a thread of its own, because it reads and writes files and is busy
//! with every single value. [`Running`] tells how far it is; dropping it stops
//! the job, takes back what isn't finished, and leaves no half files behind.

mod backup;
mod control;
mod define;
mod error;
mod export;
mod file;
mod generate;
mod import;
mod job;
mod plain;
pub mod read;
mod script;
mod text;
mod xlsx;

pub use backup::{
    Archive, ArchiveItem, Backup, BackupFormat, BackupTerms, BackupTools, Content, Program,
    Restore, RestoreErrors, is_archive,
};
pub use control::{Control, Progress, Running, stop_all};
pub use error::{ErrorKind, JobError};
pub(crate) use export::closed;
pub use export::{
    CsvOptions, ExcelOptions, Export, ExportFormat, Exported, IfExists, InsertOptions, JsonOptions,
    JsonShape, Source, Target, export_loaded, is_folder, preview_loaded, suggest_name,
};
pub use file::{Compression, Output, open_input};
pub use generate::{ColumnPlan, Generate, Generator, Spread};
pub(crate) use import::load;
pub use import::{
    BadRow, Commit, DateOrder, FileColumn, Guess, Import, ImportMode, Imported, Mapping, NewColumn,
    NewTable, OnError, ValueOptions, Wanted, convert, guess, keep_json, match_columns, tidy_name,
};
pub(crate) use job::count;
pub use job::{Job, Report};
pub use script::{Ran, RunSql, Sql};

/// By the name of the file.
fn compression_of(target: &Target) -> Compression {
    match target {
        Target::File(path) => Compression::of(path),
        Target::Stdout => Compression::None,
    }
}
