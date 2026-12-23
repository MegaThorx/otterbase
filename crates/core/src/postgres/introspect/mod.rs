//! Reads the catalog with one query per kind of object, whatever the number
//! of objects, and puts the pieces together off the network threads.

mod build;
mod queries;
mod scope;

pub(super) use build::{relation_kind, routine_kind, type_kind};

use crate::{
    QueryError, Rows, Session,
    catalog::{Catalog, Introspect},
};
use scope::Scope;

/// The answers to [`queries`].
struct Answers {
    schemas: Rows,
    contents: Option<Contents>,
    server: Option<Server>,
}

struct Contents {
    relations: Rows,
    parents: Rows,
    columns: Rows,
    constraints: Rows,
    indexes: Rows,
    triggers: Rows,
    policies: Rows,
    rules: Rows,
    statistics: Rows,
    routines: Rows,
    sequences: Rows,
    types: Rows,
    default_privileges: Rows,
    dependencies: Option<Rows>,
}

struct Server {
    databases: Rows,
    extensions: Rows,
    roles: Rows,
    foreign_servers: Rows,
    publications: Rows,
}

pub(super) async fn introspect(
    session: &Session,
    what: &Introspect,
) -> Result<Catalog, QueryError> {
    // The server leaves out the schema of names on the search path. Without
    // one, names read the same for every user and database.
    // Compiling these queries takes the server longer than running them.
    session
        .fetch("select set_config('search_path', '', false), set_config('jit', 'off', false)")
        .await?;
    let major = session.server().major;
    let schemas = session.fetch(&queries::schemas()).await?;
    let contents = match Scope::new(what, major, session.driver().dialect()) {
        Some(scope) => Some(contents(session, &scope).await?),
        None => None,
    };
    let server = match what.server_objects {
        true => Some(Server {
            databases: session.fetch(&queries::databases(major)).await?,
            extensions: session.fetch(queries::EXTENSIONS).await?,
            roles: session.fetch(&queries::roles(major)).await?,
            foreign_servers: session.fetch(&queries::foreign_servers()).await?,
            publications: session.fetch(&queries::publications(major)).await?,
        }),
        false => None,
    };
    let answers = Answers {
        schemas,
        contents,
        server,
    };
    let wanted = what.schemas.clone();
    tokio::task::spawn_blocking(move || build::catalog(&answers, &wanted))
        .await
        .map_err(|_| QueryError::new("The catalog couldn't be read."))
}

async fn contents(session: &Session, scope: &Scope) -> Result<Contents, QueryError> {
    let fetch = async |sql: String| session.fetch(&sql).await;
    Ok(Contents {
        relations: fetch(queries::relations(scope)).await?,
        parents: fetch(queries::parents(scope)).await?,
        columns: fetch(queries::columns(scope)).await?,
        constraints: fetch(queries::constraints(scope)).await?,
        indexes: fetch(queries::indexes(scope)).await?,
        triggers: fetch(queries::triggers(scope)).await?,
        policies: fetch(queries::policies(scope)).await?,
        rules: fetch(queries::rules(scope)).await?,
        statistics: fetch(queries::statistics(scope)).await?,
        routines: fetch(queries::routines(scope)).await?,
        sequences: fetch(queries::sequences(scope)).await?,
        types: fetch(queries::types(scope)).await?,
        default_privileges: fetch(queries::default_privileges(scope)).await?,
        dependencies: match scope.definitions {
            true => Some(fetch(queries::dependencies(scope)).await?),
            false => None,
        },
    })
}
