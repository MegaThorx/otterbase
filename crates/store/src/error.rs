use std::{fmt, io};

#[derive(Debug)]
pub enum StoreError {
    Folder(io::Error),
    Database(rusqlite::Error),
    /// Something that can't be written as JSON.
    Json(serde_json::Error),
    /// The store's thread is gone.
    Closed,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Folder(error) => write!(f, "The data folder can't be used: {error}"),
            Self::Database(error) => write!(f, "The local database can't be used: {error}"),
            Self::Json(error) => write!(f, "This can't be saved: {error}"),
            Self::Closed => f.write_str("The local database is closed."),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Folder(error)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}
