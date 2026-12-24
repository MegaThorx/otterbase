//! Prepares `psql` for the terminal.

use std::path::Path;

use async_trait::async_trait;

use super::{
    door::{self, Door},
    programs,
};
use crate::{
    Connection,
    client::{Client, ClientError, ClientProgram},
};

const NAME: &str = "psql";

pub struct Psql;

#[async_trait]
impl ClientProgram for Psql {
    fn name(&self) -> &'static str {
        NAME
    }

    fn comes_with(&self) -> &'static str {
        "PostgreSQL"
    }

    async fn prepare(
        &self,
        connection: &Connection,
        folder: Option<&Path>,
        read_only: bool,
    ) -> Result<Client, ClientError> {
        let folder = folder.map(Path::to_owned);
        let found = tokio::task::spawn_blocking(move || {
            let found = programs::installed(NAME, folder.as_deref());
            if found.is_empty() {
                return Err(ClientError::Missing {
                    message: match folder {
                        Some(folder) => format!("psql wasn't found in {}.", folder.display()),
                        None => "psql isn't installed on this computer.".into(),
                    },
                    install: programs::install_command(),
                });
            }
            Ok(found)
        });
        let found = found
            .await
            .map_err(|_| ClientError::Failed("psql couldn't be looked for.".into()))??;
        // An older one works, but describes tables of a newer server wrongly.
        let fitting = found
            .iter()
            .find(|program| program.major >= connection.server().major)
            .or_else(|| found.iter().max_by_key(|program| program.major));
        let Some(program) = fitting else {
            return Err(ClientError::Failed("psql couldn't be looked for.".into()));
        };
        let mut door = Door::open(connection).await?;
        if read_only {
            door.make_read_only();
        }
        Ok(Client {
            program: program.path.clone(),
            // Asking for a password here would only confuse: ours is in the
            // file, and if the server wants another one, it says so.
            arguments: vec!["--no-password".into()],
            environment: std::mem::take(&mut door.environment),
            without: door::foreign_variables(),
            keep: Box::new(door),
        })
    }
}
