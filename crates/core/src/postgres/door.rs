//! What a program that uses `libpq` needs to connect like we do.

use std::{ffi::OsString, fmt, fs, io, io::Write as _, path::Path};

use tempfile::TempDir;

use super::{
    proxy::{PORT, Proxy},
    url::{APPLICATION_NAME, OPTIONS},
};
use crate::{Connection, client::ClientError, error::ConnectError, process};

#[derive(Debug)]
pub enum DoorError {
    Connection(ConnectError),
    /// It can't be written to the file that `libpq` reads.
    Password,
    File(io::Error),
}

impl fmt::Display for DoorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(error) => error.fmt(f),
            Self::Password => {
                f.write_str("The PostgreSQL programs can't use a password with a line break.")
            }
            Self::File(error) => write!(
                f,
                "A private file for the PostgreSQL programs can't be made: {error}."
            ),
        }
    }
}

impl From<ConnectError> for DoorError {
    fn from(error: ConnectError) -> Self {
        Self::Connection(error)
    }
}

impl From<io::Error> for DoorError {
    fn from(error: io::Error) -> Self {
        Self::File(error)
    }
}

impl From<DoorError> for ClientError {
    fn from(error: DoorError) -> Self {
        Self::Failed(error.to_string())
    }
}

/// The private way to the server. It is open until this is dropped.
pub struct Door {
    proxy: Proxy,
    /// Holds the password, if there is one.
    folder: TempDir,
    pub environment: Vec<(String, OsString)>,
}

impl Door {
    pub async fn open(connection: &Connection) -> Result<Self, DoorError> {
        let proxy = Proxy::open(connection).await?;
        let folder = process::private_folder()?;
        let mut door = Self {
            proxy,
            folder,
            environment: Vec::new(),
        };
        let params = &connection.profile().params;
        let mut options = params.options.get(OPTIONS).cloned().unwrap_or_default();
        if params.read_only {
            options.push_str(READ_ONLY);
        }
        let name = params.options.get(APPLICATION_NAME).map(String::as_str);
        let host = door.proxy.folder().as_os_str().to_owned();
        door.set("PGHOST", host);
        for (variable, value) in [
            ("PGPORT", PORT.to_string().as_str()),
            // Without one, a program gives its own.
            ("PGAPPNAME", name.unwrap_or_default()),
            ("PGUSER", &params.user),
            ("PGDATABASE", &params.database),
            ("PGOPTIONS", options.trim_start()),
            // All of this is done on the other side of the socket.
            ("PGSSLMODE", "disable"),
            ("PGGSSENCMODE", "disable"),
            ("PGCHANNELBINDING", "disable"),
        ] {
            if !value.is_empty() {
                door.set(variable, value);
            }
        }
        if let Some(password) = connection.credentials().password {
            // Only for this door, so that `\connect` to another server
            // doesn't hand it out.
            let host = door.proxy.folder().to_string_lossy().into_owned();
            let line = pass_line(&host, &params.user, password.reveal())?;
            let file = door.folder.path().join("pass");
            write_private(&file, line.as_bytes())?;
            door.set("PGPASSFILE", file);
        }
        Ok(door)
    }

    /// A private place that is gone when this is dropped.
    pub fn folder(&self) -> &Path {
        self.folder.path()
    }

    /// Lets the session of the program start read-only.
    pub fn make_read_only(&mut self) {
        let mut variables = self.environment.iter_mut();
        match variables.find(|(name, _)| name == "PGOPTIONS") {
            Some((_, options)) => options.push(READ_ONLY),
            None => self.set("PGOPTIONS", READ_ONLY.trim_start()),
        }
    }

    fn set(&mut self, name: &str, value: impl Into<OsString>) {
        self.environment.push((name.to_owned(), value.into()));
    }
}

const READ_ONLY: &str = " -c default_transaction_read_only=on";

/// Settings of the user's for `libpq`, which would lead somewhere else.
pub fn foreign_variables() -> Vec<String> {
    let names = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok());
    names.filter(|name| name.starts_with("PG")).collect()
}

fn pass_line(host: &str, user: &str, password: &str) -> Result<String, DoorError> {
    if password.contains(['\n', '\r', '\0']) {
        return Err(DoorError::Password);
    }
    let escape = |text: &str| text.replace('\\', "\\\\").replace(':', "\\:");
    let user = match user {
        "" => "*".to_owned(),
        user => escape(user),
    };
    let (host, password) = (escape(host), escape(password));
    Ok(format!("{host}:*:*:{user}:{password}\n"))
}

/// Writes a new file that nobody else can read.
pub fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.open(path)?.write_all(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_escaped() {
        let line = pass_line("/run/a", "me:x", r"a:b\c").unwrap();
        assert_eq!(line, "/run/a:*:*:me\\:x:a\\:b\\\\c\n");
        assert_eq!(pass_line("/r", "", "p").unwrap(), "/r:*:*:*:p\n");
        assert!(pass_line("/r", "", "a\nb").is_err());
    }
}
