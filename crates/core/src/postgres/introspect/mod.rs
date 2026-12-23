//! Reads the catalog with one query per kind of object, whatever the number
//! of objects, and puts the pieces together off the network threads.

mod build;
mod queries;

use crate::{
    QueryError, Rows, Session,
    catalog::{Catalog, Introspect, ObjectName, Schemas},
    data::TableDetails,
};

/// The answers to [`queries`].
struct Answers {
    schemas: Rows,
    contents: Option<Contents>,
    server: Option<Server>,
}

#[derive(Default)]
struct Contents {
    relations: Rows,
    columns: Rows,
    constraints: Rows,
    indexes: Rows,
    triggers: Rows,
    policies: Rows,
    routines: Rows,
    sequences: Rows,
    types: Rows,
}

struct Server {
    databases: Rows,
    extensions: Rows,
    roles: Rows,
}

pub(super) async fn introspect(
    session: &Session,
    what: &Introspect,
) -> Result<Catalog, QueryError> {
    // The server leaves out the schema of names on the search path. Without
    // one, names read the same for every user and database.
    session.fetch("set search_path = ''").await?;
    let schemas = session.fetch(queries::SCHEMAS).await?;
    let contents = match &what.schemas {
        Schemas::None => None,
        Schemas::Named(names) if names.is_empty() => None,
        Schemas::Named(names) => {
            let names: Vec<_> = names
                .iter()
                .map(|name| session.driver().dialect().quote_literal(name))
                .collect();
            let filter = format!("n.nspname in ({})", names.join(", "));
            Some(contents(session, &filter, what.definitions).await?)
        }
        Schemas::User => {
            let filter = format!("not {}", queries::IS_SYSTEM);
            Some(contents(session, &filter, what.definitions).await?)
        }
    };
    let server = match what.server_objects {
        true => Some(Server {
            databases: session.fetch(queries::DATABASES).await?,
            extensions: session.fetch(queries::EXTENSIONS).await?,
            roles: session.fetch(queries::ROLES).await?,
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

/// Reads one table with everything that matters for its rows.
pub(super) async fn describe_table(
    session: &Session,
    table: &ObjectName,
) -> Result<Option<TableDetails>, QueryError> {
    let dialect = session.driver().dialect();
    let filter = format!(
        "n.nspname = {} and c.relname = {}",
        dialect.quote_literal(&table.schema),
        dialect.quote_literal(&table.name)
    );
    session.fetch("set search_path = ''").await?;
    let relations = session.fetch(&queries::relations(&filter, false)).await?;
    let Some(id) = relations.iter().next().and_then(|row| row.parse::<u32>(1)) else {
        return Ok(None);
    };
    let parts = build::TableParts {
        relations,
        columns: session.fetch(&queries::columns(&filter)).await?,
        constraints: session.fetch(&queries::constraints(&filter)).await?,
        indexes: session.fetch(&queries::indexes(&filter)).await?,
        keys: session.fetch(&queries::keys(id)).await?,
        references: session.fetch(&queries::references(id)).await?,
        column_details: session.fetch(&queries::column_details(id)).await?,
        privileges: session.fetch(&queries::table_privileges(id)).await?,
    };
    Ok(build::table(table, parts))
}

async fn contents(
    session: &Session,
    filter: &str,
    definitions: bool,
) -> Result<Contents, QueryError> {
    let fetch = async |sql: String| session.fetch(&sql).await;
    Ok(Contents {
        relations: fetch(queries::relations(filter, definitions)).await?,
        columns: fetch(queries::columns(filter)).await?,
        constraints: fetch(queries::constraints(filter)).await?,
        indexes: fetch(queries::indexes(filter)).await?,
        triggers: fetch(queries::triggers(filter)).await?,
        policies: fetch(queries::policies(filter)).await?,
        routines: fetch(queries::routines(filter, definitions)).await?,
        sequences: fetch(queries::sequences(filter)).await?,
        types: fetch(queries::types(filter)).await?,
    })
}
