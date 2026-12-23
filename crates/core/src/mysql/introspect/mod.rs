//! Reads the catalog from `information_schema`, with one query per kind of
//! object, and puts the pieces together off the network threads.

mod build;
mod queries;

use crate::{
    QueryError, Rows, ServerInfo, Session,
    catalog::{Catalog, Introspect, Schemas},
};

/// The answers to [`queries`].
struct Answers {
    is_maria: bool,
    schemas: Rows,
    contents: Option<Contents>,
    /// Users and roles, if asked for.
    roles: Option<Roles>,
}

#[derive(Default)]
struct Contents {
    tables: Rows,
    views: Rows,
    columns: Rows,
    indexes: Rows,
    key_columns: Rows,
    key_rules: Rows,
    checks: Rows,
    partitions: Rows,
    triggers: Rows,
    routines: Rows,
    parameters: Rows,
    events: Rows,
    sequences: Rows,
}

#[derive(Default)]
struct Roles {
    users: Rows,
    members: Rows,
}

/// What a server knows depends on its version.
#[derive(Debug, Clone, Copy)]
struct Version {
    is_maria: bool,
    number: (u32, u32, u32),
}

impl Version {
    fn of(server: &ServerInfo) -> Self {
        let mut parts = server
            .version
            .split(['.', '-'])
            .map(|part| part.parse().unwrap_or(0));
        let mut next = || parts.next().unwrap_or(0);
        Self {
            is_maria: server.version.contains("MariaDB"),
            number: (next(), next(), next()),
        }
    }

    /// Whether it is at least one of these versions of MySQL or MariaDB.
    fn since(self, mysql: (u32, u32, u32), maria: (u32, u32, u32)) -> bool {
        self.number >= if self.is_maria { maria } else { mysql }
    }
}

pub(super) async fn introspect(
    session: &Session,
    what: &Introspect,
) -> Result<Catalog, QueryError> {
    let version = Version::of(session.server());
    let schemas = session.fetch(queries::SCHEMAS).await?;
    let contents = match &what.schemas {
        Schemas::None => None,
        Schemas::Named(names) if names.is_empty() => None,
        Schemas::Named(names) => {
            let quote = |name: &String| session.driver().dialect().quote_literal(name);
            let names: Vec<_> = names.iter().map(quote).collect();
            let filter = match names.as_slice() {
                // MariaDB opens every table there is unless it is written so.
                [name] => format!("= {name}"),
                _ => format!("in ({})", names.join(", ")),
            };
            Some(contents(session, version, &filter, what.definitions).await?)
        }
        Schemas::User => {
            let filter = format!("not in ({})", queries::SYSTEM);
            Some(contents(session, version, &filter, what.definitions).await?)
        }
    };
    let roles = match what.server_objects {
        // Only administrators may read these.
        true => Some(Roles {
            users: session
                .fetch(&queries::users(version))
                .await
                .unwrap_or_default(),
            members: session
                .fetch(queries::members(version))
                .await
                .unwrap_or_default(),
        }),
        false => None,
    };
    let answers = Answers {
        is_maria: version.is_maria,
        schemas,
        contents,
        roles,
    };
    let wanted = what.schemas.clone();
    tokio::task::spawn_blocking(move || build::catalog(&answers, &wanted))
        .await
        .map_err(|_| QueryError::new("The catalog couldn't be read."))
}

async fn contents(
    session: &Session,
    version: Version,
    filter: &str,
    definitions: bool,
) -> Result<Contents, QueryError> {
    let fetch = async |sql: String| session.fetch(&sql).await;
    let fetch_if = async |known: bool, sql: String| match known {
        true => session.fetch(&sql).await,
        false => Ok(Rows::default()),
    };
    Ok(Contents {
        tables: fetch(queries::tables(filter)).await?,
        views: fetch_if(definitions, queries::views(filter)).await?,
        columns: fetch(queries::columns(filter)).await?,
        indexes: fetch(queries::indexes(filter, version)).await?,
        key_columns: fetch(queries::key_columns(filter)).await?,
        key_rules: fetch(queries::key_rules(filter)).await?,
        checks: fetch_if(
            version.since((8, 0, 16), (10, 3, 10)),
            queries::checks(filter, version),
        )
        .await?,
        partitions: fetch(queries::partitions(filter)).await?,
        triggers: fetch(queries::triggers(filter)).await?,
        routines: fetch(queries::routines(filter, definitions)).await?,
        parameters: fetch(queries::parameters(filter)).await?,
        events: fetch(queries::events(filter)).await?,
        sequences: fetch_if(
            version.is_maria && version.number >= (11, 5, 0),
            queries::sequences(filter),
        )
        .await?,
    })
}
