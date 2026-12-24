//! What a program that uses `libpq` needs to connect like we do.

use std::{ffi::OsString, fs, io::Write as _, path::Path};

use tempfile::TempDir;

use super::{
    proxy::{PORT, Proxy},
    url::{APPLICATION_NAME, OPTIONS},
};
use crate::{Connection, client::ClientError, process};

/// The private way to the server. It is open until this is dropped.
pub struct Door {
    proxy: Proxy,
    /// Holds the password, if there is one.
    folder: TempDir,
    pub environment: Vec<(String, OsString)>,
}

impl Door {
    pub async fn open(connection: &Connection) -> Result<Self, ClientError> {
        let proxy = Proxy::open(connection).await;
        let proxy = proxy.map_err(|error| ClientError::Failed(error.message))?;
        let folder = process::private_folder().map_err(|error| unusable(&error))?;
        let mut door = Self {
            proxy,
            folder,
            environment: Vec::new(),
        };
        let params = &connection.profile().params;
        let mut options = params.options.get(OPTIONS).cloned().unwrap_or_default();
        if params.read_only {
            options.push_str(" -c default_transaction_read_only=on");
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
            write_private(&file, line.as_bytes()).map_err(|error| unusable(&error))?;
            door.set("PGPASSFILE", file);
        }
        Ok(door)
    }

    fn set(&mut self, name: &str, value: impl Into<OsString>) {
        self.environment.push((name.to_owned(), value.into()));
    }
}

/// Settings of the user's for `libpq`, which would lead somewhere else.
pub fn foreign_variables() -> Vec<String> {
    let names = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok());
    names.filter(|name| name.starts_with("PG")).collect()
}

fn pass_line(host: &str, user: &str, password: &str) -> Result<String, ClientError> {
    if password.contains(['\n', '\r', '\0']) {
        return Err(ClientError::Failed(
            "The PostgreSQL programs can't use a password with a line break.".into(),
        ));
    }
    let escape = |text: &str| text.replace('\\', "\\\\").replace(':', "\\:");
    let user = match user {
        "" => "*".to_owned(),
        user => escape(user),
    };
    let (host, password) = (escape(host), escape(password));
    Ok(format!("{host}:*:*:{user}:{password}\n"))
}

fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.open(path)?.write_all(content)
}

fn unusable(error: &std::io::Error) -> ClientError {
    ClientError::Failed(format!(
        "A private file for the PostgreSQL programs can't be made: {error}."
    ))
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
