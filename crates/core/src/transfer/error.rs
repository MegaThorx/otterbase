use std::{fmt, io, path::Path};

use crate::{ConnectError, QueryError};

/// Why a job failed, roughly. The command line turns it into its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The job asks for something that can't be done.
    Invalid,
    /// Something refuses it on purpose, such as a read-only connection.
    Refused,
    /// The server can't be reached.
    Connection,
    /// The server refused a statement.
    Database,
    /// A file can't be read or written.
    File,
    /// Whoever read what this writes is gone, as after `| head`.
    Closed,
    /// The rows themselves are the problem.
    Data,
    /// A program that is needed is missing or failed.
    Program,
    Cancelled,
}

/// Why a job failed, ready for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobError {
    pub kind: ErrorKind,
    pub message: String,
}

impl JobError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, message)
    }

    pub fn data(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Data, message)
    }

    pub(crate) fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "Cancelled.")
    }

    /// `doing` is what can't be done, such as `written`.
    pub(crate) fn file(path: &Path, doing: &str, error: &io::Error) -> Self {
        let reason = match error.kind() {
            io::ErrorKind::NotFound if doing == "read" => "it doesn't exist.".to_owned(),
            io::ErrorKind::NotFound => "its folder doesn't exist.".to_owned(),
            io::ErrorKind::PermissionDenied => "you don't have permission.".to_owned(),
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
                "there is no space left.".to_owned()
            }
            io::ErrorKind::IsADirectory => "it is a folder.".to_owned(),
            io::ErrorKind::ReadOnlyFilesystem => "that place is read-only.".to_owned(),
            _ => format!("{error}."),
        };
        let kind = match error.kind() {
            io::ErrorKind::BrokenPipe => ErrorKind::Closed,
            _ => ErrorKind::File,
        };
        Self::new(
            kind,
            format!("{} can't be {doing}: {reason}", path.display()),
        )
    }

    /// Puts what was being done in front.
    pub(crate) fn during(mut self, what: impl fmt::Display) -> Self {
        if self.kind != ErrorKind::Cancelled {
            self.message = format!("{what}: {}", self.message);
        }
        self
    }
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JobError {}

impl From<QueryError> for JobError {
    fn from(error: QueryError) -> Self {
        Self::new(ErrorKind::Database, error.message)
    }
}

impl From<ConnectError> for JobError {
    fn from(error: ConnectError) -> Self {
        Self::new(ErrorKind::Connection, error.to_string())
    }
}
