//! The command line programs that databases bring along, such as `psql`.

use std::{any::Any, ffi::OsString, fmt, path::PathBuf};

use async_trait::async_trait;

use crate::{Connection, ServerInfo};

/// A driver's own command line program.
#[async_trait]
pub trait ClientProgram: Send + Sync {
    /// What it is called, such as `psql`.
    fn name(&self) -> &'static str;

    /// The same for a server that is known, as relatives call theirs
    /// differently.
    fn name_for(&self, _server: &ServerInfo) -> &'static str {
        self.name()
    }

    /// What it is installed with, such as `PostgreSQL`.
    fn comes_with(&self) -> &'static str;

    /// Finds the program and opens a way to the server for it. A password must
    /// never end up among the arguments, which everyone on the computer can
    /// read. With `read_only`, its session starts read-only even if the
    /// connection is not.
    async fn prepare(
        &self,
        connection: &Connection,
        folder: Option<&std::path::Path>,
        read_only: bool,
    ) -> Result<Client, ClientError>;
}

/// Everything needed to start a program that finds its way to the server.
///
/// Keep it while the program runs: dropping it closes the way.
pub struct Client {
    pub program: PathBuf,
    pub arguments: Vec<OsString>,
    pub environment: Vec<(String, OsString)>,
    /// Variables of the user's that would lead it somewhere else.
    pub without: Vec<String>,
    /// The way itself.
    pub keep: Box<dyn Any + Send + Sync>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

/// Why a program can't be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// It isn't installed.
    Missing {
        message: String,
        /// A command that installs it, if this system is known.
        install: Option<String>,
    },
    Failed(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { message, .. } | Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ClientError {}
