//! Otterbase core: connections, query streaming, and the catalog, with no
//! knowledge of any user interface.
//!
//! All network work runs on a private thread pool. Callers talk to it through
//! channels that work with any async runtime, so an interface thread never has
//! to wait for the network.

mod access;
pub mod admin;
mod batch;
pub mod catalog;
pub mod chart;
pub mod client;
pub mod compare;
mod connection;
pub mod data;
pub mod ddl;
pub mod debug;
pub mod diagram;
pub mod dialect;
pub mod driver;
mod error;
pub mod geo;
pub mod mail;
pub mod model;
mod mysql;
#[cfg(test)]
mod noise;
mod params;
mod postgres;
pub mod private;
mod process;
pub mod rename;
mod result;
mod runtime;
pub mod schedule;
mod session;
mod socket;
pub mod sql;
mod sqlite;
pub mod transfer;
pub mod transport;
pub mod updates;

pub use access::{Access, Prompt, Prompts, Question};
pub use batch::{Cell, RowBatch, Storage, Stored};
pub use connection::Connection;
pub use dialect::Dialect;
pub use driver::{
    Capabilities, Driver, DriverConnection, Encryption, Identity, Outcome, ServerInfo,
};
pub use error::{ConnectError, ConnectErrorKind, QueryError};
pub use params::file_options;
pub use params::{
    ConnectionColor, ConnectionParams, ConnectionProfile, Credentials, Environment, HostPort,
    Outdated, Password, Remember, SshSettings, TlsMode, TlsSettings, is_remote_host,
};
pub use result::{ColumnInfo, ColumnSource, Notice, QueryEvent, StatementSummary, TypeCategory};
pub use runtime::{Core, Pending, parse_url};
pub use session::{
    CopyChunk, CopyError, CopyIn, CopyOut, CopySink, CopySource, CopyStep, LogEntry, Origin,
    Output, Query, Request, Row, Rows, Session, StatementLog, Status, Step, TransactionState,
    arrival,
};
