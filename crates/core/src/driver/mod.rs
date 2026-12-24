//! What a database has to provide to work in Otterbase.
//!
//! To add one: write a module with a type that implements [`Driver`], and list
//! it in [`ALL`]. Nothing in the interface names a particular database.

mod capabilities;

use std::{any::Any, fs::File, path::Path, sync::Arc};

use async_trait::async_trait;

use crate::{
    Access, ColumnInfo, ConnectError, ConnectionParams, Credentials, QueryError,
    admin::Administration,
    catalog::{Catalog, Introspect, ObjectName, ObjectRef, RelationSize, Usage},
    client::ClientProgram,
    compare::Workbench,
    data::TableDetails,
    debug::Debugger,
    dialect::Dialect,
    mysql::MySql,
    postgres::Postgres,
    session::{CopyError, CopySink, CopySource, Output, Session, Status},
    sqlite::Sqlite,
    transfer::BackupTools,
    transport::{Target, Transport},
};

pub use capabilities::Capabilities;

/// Every driver in this build.
pub const ALL: &[&dyn Driver] = &[
    &Postgres, &MySql, &Sqlite,
    //
];

/// The driver with this [`Driver::id`].
pub fn by_id(id: &str) -> Option<&'static dyn Driver> {
    ALL.iter().copied().find(|driver| driver.id() == id)
}

/// The driver for a database URL, or whatever else describes a connection.
pub fn by_url(url: &str) -> Option<&'static dyn Driver> {
    ALL.iter().copied().find(|driver| driver.recognizes(url))
}

/// Whether writing over a file would destroy a database. Somebody may even have
/// it open.
pub fn is_database(path: &Path) -> bool {
    let is_empty = path.metadata().is_ok_and(|found| found.len() == 0);
    !is_empty && by_file(path).is_some()
}

/// The driver for a file on the disk, by its first bytes or by its name if it
/// is empty. Reads the disk.
pub fn by_file(path: &Path) -> Option<&'static dyn Driver> {
    // Opening anything else, such as a pipe, could wait forever.
    if !path.metadata().ok()?.is_file() {
        return None;
    }
    let start = read_start(path).unwrap_or_default();
    let ending = path.extension().and_then(|ending| ending.to_str());
    let ending = ending.unwrap_or_default().to_ascii_lowercase();
    ALL.iter().copied().find(|driver| {
        let has_ending = driver.file_endings().contains(&ending.as_str());
        // A name that promises a database gets a better message when it is
        // opened than anybody could give here.
        driver.is_file() && (driver.starts_file(&start) || has_ending)
    })
}

/// The first bytes of a file, by which its kind can be told. Open files with
/// this and with [`open_input`](crate::transfer::open_input) only: see
/// [`sqlite::is_database`](crate::sqlite::is_database).
pub fn read_start(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    if crate::sqlite::is_database(path) {
        return Ok(crate::sqlite::START.to_vec());
    }
    let mut start = Vec::new();
    File::open(path)?.take(512).read_to_end(&mut start)?;
    Ok(start)
}

#[async_trait]
pub trait Driver: Send + Sync + 'static {
    /// Written into saved connections, so it never changes.
    fn id(&self) -> &'static str;

    fn name(&self) -> &'static str;

    fn url_schemes(&self) -> &'static [&'static str];

    /// Whether [`Driver::parse_url`] is meant for this text.
    fn recognizes(&self, url: &str) -> bool {
        let scheme = url.trim().split_once("://").map(|(scheme, _)| scheme);
        scheme.is_some_and(|scheme| self.url_schemes().contains(&scheme))
    }

    /// `None` if there is no server: the database is a file, which
    /// [`ConnectionParams::file`] names.
    fn default_port(&self) -> Option<u16>;

    /// Whether the database is a file.
    fn is_file(&self) -> bool {
        self.default_port().is_none()
    }

    /// How the names of its files usually end.
    fn file_endings(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether these can be the first bytes of its files.
    fn starts_file(&self, _start: &[u8]) -> bool {
        false
    }

    /// Makes a file with an empty database. Never replaces one.
    fn create_file(&self, _path: &str) -> Result<(), ConnectError> {
        Err(ConnectError::unsupported(
            "There are no files for this database.",
        ))
    }

    /// What has to stay open for as long as a connection does, even if it has
    /// no session, and the settings that its sessions open with then.
    fn hold(
        &self,
        _params: &ConnectionParams,
    ) -> Option<(ConnectionParams, Box<dyn Any + Send + Sync>)> {
        None
    }

    /// What `params` calls a schema of `other`, if both are the same file,
    /// where nobody else can read while one of them writes.
    fn same_file(
        &self,
        _params: &ConnectionParams,
        _other: &ConnectionParams,
        _schema: &str,
    ) -> Option<String> {
        None
    }

    /// Notices what others do to a database that is a file. Servers would have
    /// to be asked again and again, so there it is up to the user.
    fn watcher(&self, _params: &ConnectionParams) -> Option<Box<dyn Watcher>> {
        None
    }

    /// Whether a connection sees all databases of its server, as schemas.
    fn shows_all_databases(&self) -> bool {
        false
    }

    fn dialect(&self) -> &'static dyn Dialect;

    /// The name in [`ConnectionParams::options`] that, with the value `true`,
    /// lets a password go to a server that can't prove who it is without
    /// encryption. `None` if a login never needs that.
    fn trust_option(&self) -> Option<&'static str> {
        None
    }

    /// Finds out what a script defines, if that takes no server.
    fn workbench(&self) -> Option<&'static dyn Workbench> {
        None
    }

    /// Its own command line program, which runs in the terminal.
    fn client(&self) -> Option<&'static dyn ClientProgram> {
        None
    }

    /// What it can do for looking after a server, if anything.
    fn administration(&self) -> Option<&'static dyn Administration> {
        None
    }

    /// Goes through its routines step by step, if anything can.
    fn debugger(&self) -> Option<&'static dyn Debugger> {
        None
    }

    /// The schema that is meant when nobody names one. `None` if there is
    /// none with these settings.
    fn default_schema(&self, params: &ConnectionParams) -> Option<String> {
        let _ = params;
        None
    }

    /// Splits a URL into what may be saved and what may not. An error must not
    /// quote the URL, which can hold a password.
    fn parse_url(&self, url: &str) -> Result<(ConnectionParams, Credentials), ConnectError>;

    /// Every server that [`Driver::connect`] may open with its transport.
    fn targets(&self, params: &ConnectionParams) -> Vec<Target>;

    /// Opens a connection through `transport`, and asks through `access` for
    /// what is missing. Each host gets `params.connect_timeout`, measured with
    /// [`Access::within`]. If `params.read_only` is set, the server must refuse
    /// to write on it.
    async fn connect(
        &self,
        params: &ConnectionParams,
        access: &Access,
        transport: Arc<dyn Transport>,
    ) -> Result<Box<dyn DriverConnection>, ConnectError>;

    /// Reads the parts of the catalog that are asked for, in few and large
    /// queries.
    async fn introspect(&self, session: &Session, what: &Introspect)
    -> Result<Catalog, QueryError>;

    /// How much space the tables of a schema take up, sorted by name.
    async fn sizes(
        &self,
        session: &Session,
        schema: &str,
        table: Option<&str>,
    ) -> Result<Vec<RelationSize>, QueryError>;

    /// What in the database uses the object.
    async fn usages(&self, session: &Session, object: &ObjectRef)
    -> Result<Vec<Usage>, QueryError>;

    /// Fills in the names that a result's own description leaves out.
    async fn resolve_columns(
        &self,
        session: &Session,
        columns: &mut [ColumnInfo],
    ) -> Result<(), QueryError>;

    /// Whether a statement for which [`Dialect::only_reads`] is true really
    /// changes nothing, given what the catalog says about the names in it. A
    /// view can call a function that writes. Any doubt means no, which only
    /// takes longer. `session` is another one than runs the statement.
    async fn only_reads(&self, session: &Session, statement: &str) -> bool;

    /// Reads what is needed to show and change the rows of one table. `None`
    /// if there is no such table.
    async fn describe_table(
        &self,
        session: &Session,
        table: &ObjectName,
    ) -> Result<Option<TableDetails>, QueryError>;

    /// The programs that back up and restore, if there are any for it.
    fn backup_tools(&self) -> Option<&'static dyn BackupTools> {
        None
    }
}

/// What happened to a database without the session that asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outside {
    Changed {
        /// Not only rows.
        tables: bool,
        /// Certainly not by a session of this program.
        by_others: bool,
    },
    /// This file was deleted, or replaced by another one. What sessions write
    /// from now on is lost.
    Gone(String),
}

#[async_trait]
pub trait Watcher: Send {
    /// Has to be cheap, as it is called every second.
    async fn look(&mut self, session: &Session) -> Option<Outside>;
}

/// An open connection. Only [`Session`] uses it, and only for one statement at
/// a time.
#[async_trait]
pub trait DriverConnection: Send {
    fn server(&self) -> &ServerInfo;

    /// Kept up to date by the connection for as long as it lives.
    fn status(&self) -> Arc<Status>;

    /// Runs one statement and delivers its rows. Returns only once the server
    /// is entirely done with it, including a cancel request, so that nothing
    /// can leak into the next statement.
    async fn run(&mut self, statement: &str, output: &mut Output) -> Result<Outcome, QueryError>;

    /// Lets the server read a statement without running it. `None` if there is
    /// no way to do that without any effect. An error counts its offset within
    /// the statement.
    async fn examine(&mut self, _statement: &str) -> Option<Result<(), QueryError>> {
        None
    }

    /// Runs one statement that reads rows from the client, and returns once
    /// the server is done, like [`run`](DriverConnection::run). Rows of a
    /// source that aborts must not be kept.
    async fn copy_in(
        &mut self,
        _statement: &str,
        _rows: &mut CopySource,
    ) -> Result<Outcome, CopyError> {
        Err(QueryError::new("This database can't take rows in bulk.").into())
    }

    /// Runs one statement that writes rows to the client, in pieces that end
    /// with a whole row.
    async fn copy_out(
        &mut self,
        _statement: &str,
        _rows: &mut CopySink,
    ) -> Result<Outcome, CopyError> {
        Err(QueryError::new("This database can't send rows in bulk.").into())
    }
}

/// How a statement ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Rows returned or changed.
    pub rows: u64,
    /// What the server says it did, such as `CREATE TABLE`.
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerInfo {
    /// As the server writes it, such as `18.1`.
    pub version: String,
    /// The first number of the version.
    pub major: u32,
    /// What this server can do, which may be less than its driver can.
    pub capabilities: Capabilities,
    /// `None` if anyone on the way can read along.
    pub encryption: Option<Encryption>,
    /// Nothing can be written, though nobody asked for that: the file or its
    /// disk is protected.
    pub is_protected: bool,
    /// The names of tables are only the same if their case is.
    pub exact_table_names: bool,
    /// New sessions refuse queries that leave columns out of `group by`.
    pub full_grouping: bool,
}

/// How a connection to a server is encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encryption {
    /// Such as `TLS 1.3`.
    pub version: String,
    pub identity: Identity,
}

/// What is known about who answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// Nobody checked, so it could be anyone.
    Unchecked,
    /// Someone with a certificate from a trusted authority.
    Authority,
    /// As above, and the certificate is for this host.
    Host,
}
