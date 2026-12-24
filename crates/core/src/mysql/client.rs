//! Prepares `mysql`, or `mariadb`, for the terminal.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use async_trait::async_trait;

use super::{
    door::Door,
    tools::{self, CLIENT, is_maria},
};
use crate::{
    Connection, ServerInfo,
    client::{Client, ClientError, ClientProgram},
    process,
};

pub struct MySqlClient;

/// Settings of the user's that lead nowhere else.
const HARMLESS: [&str; 6] = [
    "MYSQL_HISTFILE",
    "MYSQL_HISTIGNORE",
    "MYSQL_PS1",
    "MARIADB_HISTFILE",
    "MARIADB_HISTIGNORE",
    "MARIADB_PS1",
];

#[async_trait]
impl ClientProgram for MySqlClient {
    fn name(&self) -> &'static str {
        CLIENT[0]
    }

    fn name_for(&self, server: &ServerInfo) -> &'static str {
        CLIENT[usize::from(is_maria(&server.version))]
    }

    fn comes_with(&self) -> &'static str {
        "MySQL and MariaDB"
    }

    async fn prepare(
        &self,
        connection: &Connection,
        folder: Option<&Path>,
        read_only: bool,
    ) -> Result<Client, ClientError> {
        let name = self.name_for(connection.server());
        let is_for_maria = is_maria(&connection.server().version);
        let look_in: Option<PathBuf> = folder.map(Path::to_owned);
        let found = tokio::task::spawn_blocking(move || {
            tools::choose(&CLIENT, is_for_maria, look_in.as_deref()).ok()
        });
        let found = found
            .await
            .map_err(|_| ClientError::Failed(format!("{name} couldn't be looked for.")))?;
        let program = found.ok_or_else(|| ClientError::Missing {
            message: match folder {
                Some(folder) => format!("{name} wasn't found in {}.", folder.display()),
                None => format!("{name} isn't installed on this computer."),
            },
            install: install_command(is_for_maria),
        })?;
        let method = tools::method(&program);
        let door = Door::open_typed(connection, method, read_only)
            .await
            .map_err(|error| ClientError::Failed(error.to_string()))?;
        // What the user has set up in files counts, but these come later.
        let mut arguments = tools::way(&program, &door);
        let database = &connection.profile().params.database;
        if !database.is_empty() {
            arguments.push(OsString::from(format!("--database={database}")));
        }
        let foreign = std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned());
        let foreign = foreign.filter(|name| tools::is_ours(name));
        Ok(Client {
            program: program.path,
            arguments,
            environment: vec![tools::no_logins(&door)],
            without: foreign
                .filter(|name| !HARMLESS.contains(&name.as_str()))
                .collect(),
            keep: Box::new(door),
        })
    }
}

/// The command that installs the program here. Most systems only have that of
/// MariaDB, which works with both.
fn install_command(is_for_maria: bool) -> Option<String> {
    if cfg!(target_os = "macos") {
        let package = if is_for_maria {
            "mariadb"
        } else {
            "mysql-client"
        };
        return Some(format!("brew install {package}"));
    }
    process::for_this_system(|id| match id {
        "arch" => Some("sudo pacman -S mariadb-clients"),
        "ubuntu" if !is_for_maria => Some("sudo apt install mysql-client"),
        "debian" | "ubuntu" => Some("sudo apt install mariadb-client"),
        "fedora" | "rhel" | "centos" if !is_for_maria => Some("sudo dnf install mysql"),
        "fedora" | "rhel" | "centos" => Some("sudo dnf install mariadb"),
        "suse" | "opensuse" => Some("sudo zypper install mariadb-client"),
        "alpine" => Some("sudo apk add mariadb-client"),
        _ => None,
    })
}
