//! Prepares `sqlite3` for the terminal.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use async_trait::async_trait;

use super::{dialect::SqliteDialect, open, place};
use crate::{
    Connection, ConnectionParams, Dialect as _,
    client::{Client, ClientError, ClientProgram},
    process,
};

const NAME: &str = "sqlite3";

pub(super) struct Shell;

#[async_trait]
impl ClientProgram for Shell {
    fn name(&self) -> &'static str {
        NAME
    }

    fn comes_with(&self) -> &'static str {
        "SQLite"
    }

    async fn prepare(
        &self,
        connection: &Connection,
        folder: Option<&Path>,
        read_only: bool,
    ) -> Result<Client, ClientError> {
        let params = &connection.profile().params;
        if params.file == ConnectionParams::IN_MEMORY {
            let why = "Another program can't see a database that is only in memory.";
            return Err(ClientError::Failed(why.into()));
        }
        let look_in = folder.map(Path::to_owned);
        let found = tokio::task::spawn_blocking(move || find(look_in)).await;
        let program = found.ok().flatten().ok_or_else(|| ClientError::Missing {
            message: match folder {
                Some(folder) => format!("{NAME} wasn't found in {}.", folder.display()),
                None => format!("{NAME} isn't installed on this computer."),
            },
            install: install_command(),
        })?;
        Ok(Client {
            program,
            arguments: arguments(params, read_only || params.read_only),
            environment: Vec::new(),
            without: Vec::new(),
            keep: Box::new(()),
        })
    }
}

fn find(folder: Option<PathBuf>) -> Option<PathBuf> {
    let folders = match folder {
        Some(folder) => vec![folder],
        None => std::env::split_paths(&std::env::var_os("PATH")?).collect(),
    };
    let programs = folders
        .into_iter()
        .map(|folder| process::program_in(&folder, NAME));
    programs.into_iter().find(|program| program.is_file())
}

/// The same settings as those of our own sessions.
fn arguments(params: &ConnectionParams, read_only: bool) -> Vec<OsString> {
    // Never a new file, should this one be gone by now.
    let mode = match (open::is_immutable(params), read_only) {
        (true, _) => "mode=ro&immutable=1",
        (_, true) => "mode=ro",
        _ => "mode=rw",
    };
    let quoted = |text: &str| SqliteDialect.quote_literal(text);
    let timeout = open::busy_timeout(params).as_millis();
    let mut commands = vec![
        format!(".timeout {timeout}"),
        format!("pragma foreign_keys = {};", open::checks_keys(params)),
    ];
    commands.extend(place::attached(params).map(|(name, path)| {
        let name = SqliteDialect.quote_identifier(name);
        format!("attach {} as {name};", quoted(&place::uri(path, mode)))
    }));
    if read_only {
        commands.push("pragma query_only = on;".into());
    }
    let commands = commands.into_iter();
    let mut arguments: Vec<OsString> = commands
        .flat_map(|command| ["-cmd".into(), command.into()])
        .collect();
    arguments.push(place::uri(&params.file, mode).into());
    arguments
}

fn install_command() -> Option<String> {
    process::for_this_system(|id| match id {
        "arch" => Some("sudo pacman -S sqlite"),
        "debian" | "ubuntu" => Some("sudo apt install sqlite3"),
        "fedora" | "rhel" | "centos" => Some("sudo dnf install sqlite"),
        "suse" | "opensuse" => Some("sudo zypper install sqlite3"),
        "alpine" => Some("sudo apk add sqlite"),
        _ => None,
    })
}
