//! Reads the catalog with one query per kind of object, whatever the number
//! of objects, and puts the pieces together off the network threads.

mod build;
mod queries;
mod scope;

pub(super) use build::{relation_kind, routine_kind, type_kind};

use std::time::Duration;

use crate::{
    QueryError, Rows, Session, TransactionState,
    catalog::{Catalog, Introspect, ObjectName},
    data::TableDetails,
};
use scope::Scope;

const MAX_ATTEMPTS: u32 = 20;
/// Longer after each attempt.
const PAUSE: Duration = Duration::from_millis(5);
/// How long the server waits for a lock in each attempt, see [`prepare`].
const LOCK_WAIT: Duration = Duration::from_millis(50);
/// How long to try if somebody has something locked.
const PATIENCE: Duration = Duration::from_secs(5);

/// In one statement, as each takes the time to the server and back. Exactly
/// this may also run on read-only connections.
pub(super) const PREPARE: &str = "select set_config('search_path', '', false), \
                                  set_config('jit', 'off', false), \
                                  set_config('lock_timeout', '50ms', false)";

/// Makes a session ready for [`read`].
///
/// - The server leaves out the schema of names on the search path. Without
///   one, names read the same for every user and database.
/// - Compiling these queries takes the server longer than running them.
/// - A query here locks many tables for a moment, so it can end up in a
///   deadlock with somebody who drops some of them. After a second, the server
///   cancels one of the two. It must not be the other one, so we let go sooner
///   and try again.
pub(super) async fn prepare(session: &Session) -> Result<(), QueryError> {
    session.fetch(PREPARE).await.map(drop)
}

/// The answers to [`queries`].
struct Answers {
    schemas: Rows,
    contents: Option<Contents>,
    server: Option<Server>,
}

#[derive(Default)]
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
    available_extensions: Rows,
    roles: Rows,
    foreign_servers: Rows,
    publications: Rows,
}

pub(super) async fn introspect(
    session: &Session,
    what: &Introspect,
) -> Result<Catalog, QueryError> {
    prepare(session).await?;
    let major = session.server().major;
    let schemas = read(session, &queries::schemas()).await?;
    let mut scope = Scope::new(what, major, session.driver().dialect());
    if let (Some(start), true) = (&scope, what.dependents && what.only.is_some()) {
        let found = read(session, &queries::dependents(start)).await?;
        let of = |class: &str| -> Vec<u32> {
            let rows = found.iter().filter(|row| row.text(0) == class);
            rows.filter_map(|row| row.parse(1)).collect()
        };
        scope = Some(Scope::found(&of("r"), &of("f"), &of("t"), major));
    }
    let contents = match scope {
        Some(scope) => Some(contents(session, &scope).await?),
        None => None,
    };
    let server = match what.server_objects {
        true => Some(Server {
            databases: read(session, &queries::databases(major)).await?,
            extensions: read(session, queries::EXTENSIONS).await?,
            available_extensions: read(session, queries::AVAILABLE_EXTENSIONS).await?,
            roles: read(session, &queries::roles(major)).await?,
            foreign_servers: read(session, &queries::foreign_servers()).await?,
            publications: read(session, &queries::publications(major)).await?,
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
    let scope = Scope::table(table, session.server().major, dialect);
    prepare(session).await?;
    let relations = read(session, &queries::relations(&scope)).await?;
    let Some(id) = relations.iter().next().and_then(|row| row.parse::<u32>(1)) else {
        return Ok(None);
    };
    let parts = build::TableParts {
        relations,
        columns: read(session, &queries::columns(&scope)).await?,
        constraints: read(session, &queries::constraints(&scope)).await?,
        indexes: read(session, &queries::indexes(&scope)).await?,
        keys: read(session, &queries::keys(id)).await?,
        references: read(session, &queries::references(id, &scope)).await?,
        column_details: read(session, &queries::column_details(id)).await?,
        privileges: read(session, &queries::table_privileges(id)).await?,
    };
    Ok(build::table(table, parts))
}

async fn contents(session: &Session, scope: &Scope) -> Result<Contents, QueryError> {
    let fetch = async |sql: String| read(session, &sql).await;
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

/// Runs one of the queries here, again if an object went away meanwhile.
/// Functions such as `pg_get_viewdef` look at the present, not at the rows the
/// query has found, so they fail if somebody else drops a table at that moment.
/// It also tries again if somebody has something locked, see [`prepare`].
pub(super) async fn read(session: &Session, sql: &str) -> Result<Rows, QueryError> {
    // Only the time spent on locks. A clock would also count the time in which
    // it waits for its turn behind other queries of this session.
    let mut waited = Duration::ZERO;
    let mut dropped = 0;
    let mut locked = 0;
    loop {
        let error = match session.fetch(sql).await {
            Ok(rows) => return Ok(rows),
            // After an error, an open transaction takes no more queries.
            Err(error) if session.transaction() != TransactionState::None => return Err(error),
            Err(error) => error,
        };
        let is_locked = is_about_a_lock(&error);
        let attempts = if is_locked {
            waited += LOCK_WAIT;
            if waited > PATIENCE {
                return Err(QueryError {
                    message: "Somebody has changed a table here and not committed it yet, or \
                              is still changing it. Try again when that is done."
                        .to_owned(),
                    ..error
                });
            }
            &mut locked
        } else if is_about_a_dropped_object(&error) && dropped + 1 < MAX_ATTEMPTS {
            &mut dropped
        } else {
            return Err(error);
        };
        *attempts += 1;
        let pause = PAUSE * (*attempts).min(MAX_ATTEMPTS);
        if is_locked {
            waited += pause;
        }
        tokio::time::sleep(pause).await;
    }
}

/// Gave up waiting for one, or was in a deadlock.
fn is_about_a_lock(error: &QueryError) -> bool {
    matches!(error.code.as_deref(), Some("55P03" | "40P01"))
}

fn is_about_a_dropped_object(error: &QueryError) -> bool {
    match error.code.as_deref() {
        // Undefined tables, columns, objects, functions, and schemas
        Some("42P01" | "42703" | "42704" | "42883" | "3F000") => true,
        // "Internal error" is all that some functions say. These messages are
        // never translated.
        Some("XX000") => [
            "could not open relation",
            "cache lookup failed",
            "could not find",
        ]
        .iter()
        .any(|text| error.message.contains(text)),
        _ => false,
    }
}
