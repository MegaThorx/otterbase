//! Work that moves many rows: export, import, backup, and test data.
//!
//! A [`Job`] is plain data that can be saved and run again by the window, the
//! command line, or a schedule. It never holds a password. [`Job::start`] runs
//! it on a thread of its own, because it reads and writes files and is busy
//! with every single value. [`Running`] tells how far it is; dropping it stops
//! the job, takes back what isn't finished, and leaves no half files behind.

mod control;
mod define;
mod error;
mod export;
mod file;
mod import;
pub mod read;
mod text;
mod xlsx;

pub use control::{Control, Progress, Running};
pub use error::{ErrorKind, JobError};
pub use export::{
    CsvOptions, ExcelOptions, Export, ExportFormat, Exported, IfExists, InsertOptions, JsonOptions,
    JsonShape, Source, Target, export_loaded, is_folder, suggest_name,
};
pub use file::{Compression, Output, open_input};
pub use import::{
    BadRow, Commit, DateOrder, FileColumn, Guess, Import, ImportMode, Imported, Mapping, NewColumn,
    NewTable, OnError, ValueOptions, Wanted, convert, guess, keep_json, match_columns, tidy_name,
};
