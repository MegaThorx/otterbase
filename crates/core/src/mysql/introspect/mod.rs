//! Reads the catalog from `information_schema`, with one query per kind of
//! object, and puts the pieces together off the network threads.

mod build;
mod queries;

use super::dialect::MySqlDialect;
use crate::{
    Dialect as _, QueryError, Rows, ServerInfo, Session,
    catalog::{Catalog, Introspect, ObjectKind, ObjectName, ObjectRef, Schemas},
    data::TableDetails,
};
use queries::Granted;
pub(super) use queries::SYSTEM;

/// How often to read everything until nothing changes meanwhile. What is
/// incomplete even then is left out.
const MAX_ATTEMPTS: u32 = 3;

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
    sequence_types: Rows,
    sequences: Vec<Rows>,
    schema_privileges: Rows,
    table_privileges: Rows,
    column_privileges: Rows,
}

#[derive(Default)]
struct Roles {
    users: Rows,
    members: Rows,
    privileges: Rows,
}

/// What a server knows depends on its version.
#[derive(Debug, Clone, Copy)]
pub(super) struct Version {
    pub(super) is_maria: bool,
    pub(super) number: (u32, u32, u32),
}

impl Version {
    pub(super) fn of(server: &ServerInfo) -> Self {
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

/// Which objects to read.
struct Scope<'a> {
    /// A condition on the schema, such as `= 'shop'`.
    schemas: String,
    only: Option<&'a ObjectRef>,
}

impl<'a> Scope<'a> {
    /// `None` if nothing but the names of the schemas is asked for.
    fn new(what: &'a Introspect) -> Option<Self> {
        let schemas = match &what.schemas {
            Schemas::None => return None,
            Schemas::Named(names) => {
                let names: Vec<_> = names
                    .iter()
                    .map(|n| MySqlDialect.quote_literal(n))
                    .collect();
                match names.as_slice() {
                    [] => return None,
                    // MariaDB opens every table there is unless it is written so.
                    [name] => format!("= {name}"),
                    _ => format!("in ({})", names.join(", ")),
                }
            }
            Schemas::User => format!("not in ({})", queries::SYSTEM),
        };
        Some(Self {
            schemas,
            only: what.only.as_ref(),
        })
    }

    /// What stands behind the name of a schema, or `None` if there is nothing
    /// to read. `column` holds the names of the objects.
    fn filter(&self, column: &str, holds: impl Fn(ObjectKind) -> bool) -> Option<String> {
        match self.only {
            None => Some(self.schemas.clone()),
            Some(object) => holds(object.kind).then(|| {
                let name = MySqlDialect.quote_literal(&object.name.name);
                format!("{} and {column} = {name}", self.schemas)
            }),
        }
    }

    /// For tables and everything in them, and for sequences, which are tables
    /// as well.
    fn tables(&self, column: &str) -> Option<String> {
        self.filter(column, |kind| {
            kind.is_part() || matches!(kind, ObjectKind::Relation(_) | ObjectKind::Sequence)
        })
    }
}

pub(super) async fn introspect(
    session: &Session,
    what: &Introspect,
) -> Result<Catalog, QueryError> {
    let version = Version::of(session.server());
    let contents = match Scope::new(what) {
        Some(scope) => {
            let mut attempt = 1;
            loop {
                let contents = contents(session, version, &scope, what.definitions).await?;
                // A table that somebody drops and creates again meanwhile can
                // be there in one answer and gone in the next.
                if attempt == MAX_ATTEMPTS || build::incomplete(&contents).is_empty() {
                    break Some(contents);
                }
                attempt += 1;
            }
        }
        None => None,
    };
    // Last, so that a schema that was dropped meanwhile isn't listed.
    let schemas = session.fetch(&queries::schemas(version)).await?;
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
            privileges: session
                .fetch(&queries::privileges(Granted::Server, "true"))
                .await?,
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

/// Reads one table with everything that matters for its rows.
pub(super) async fn describe_table(
    session: &Session,
    table: &ObjectName,
) -> Result<Option<TableDetails>, QueryError> {
    let version = Version::of(session.server());
    let schema = MySqlDialect.quote_literal(&table.schema);
    let name = MySqlDialect.quote_literal(&table.name);
    let filter = format!("= {schema} and table_name = {name}");
    let fetch = async |sql: String| session.fetch(&sql).await;
    let tables = fetch(queries::tables(&filter)).await?;
    if tables.is_empty() {
        return Ok(None);
    }
    let has_checks = version.since((8, 0, 16), (10, 3, 10));
    let contents = Contents {
        tables,
        columns: fetch(queries::columns(&filter, version)).await?,
        indexes: fetch(queries::indexes(&filter, version)).await?,
        key_columns: fetch(queries::key_columns(&filter)).await?,
        key_rules: fetch(queries::key_rules(&filter)).await?,
        checks: match has_checks {
            true => fetch(queries::checks(&filter, version)).await?,
            false => Rows::default(),
        },
        partitions: fetch(queries::partitions(&filter)).await?,
        ..Contents::default()
    };
    // The server checks permissions before it notices that there is nothing to
    // do. Asking it takes roles and all else into account.
    let target = MySqlDialect.qualified_name(&table.schema, &table.name);
    let delete = format!("explain delete from {target} where false");
    let delete = session.fetch(&delete).await;
    let parts = build::TableParts {
        contents,
        references: fetch(queries::references(&schema, &name)).await?,
        engines: session.fetch(queries::ENGINES).await?,
        may_delete: !matches!(delete, Err(error) if is_denied(&error)),
    };
    Ok(build::table(table, &parts, version.is_maria))
}

fn is_denied(error: &QueryError) -> bool {
    // For the database, the table, and a column of it.
    matches!(error.code.as_deref(), Some("1044" | "1142" | "1143"))
}

async fn contents(
    session: &Session,
    version: Version,
    scope: &Scope<'_>,
    definitions: bool,
) -> Result<Contents, QueryError> {
    let fetch = async |sql: Option<String>| match sql {
        Some(sql) => session.fetch(&sql).await,
        None => Ok(Rows::default()),
    };
    let tables = scope.tables("table_name");
    let of_tables = |query: &dyn Fn(&str) -> String| tables.as_deref().map(query);
    let has_checks = version.since((8, 0, 16), (10, 3, 10));
    let types_known = version.is_maria && version.number >= (11, 5, 0);
    let routine = |kind| matches!(kind, ObjectKind::Routine(_));
    let granted = |what: Granted| {
        let filter = match what {
            Granted::Server => return None,
            Granted::Schema if scope.only.is_some() => return None,
            // It is a pattern, in which an underscore has a backslash.
            Granted::Schema => format!("replace(table_schema, char(92), '') {}", scope.schemas),
            Granted::Table | Granted::Column => format!("table_schema {}", tables.as_ref()?),
        };
        definitions.then(|| queries::privileges(what, &filter))
    };
    let mut contents = Contents {
        columns: fetch(of_tables(&|filter| queries::columns(filter, version))).await?,
        indexes: fetch(of_tables(&|filter| queries::indexes(filter, version))).await?,
        key_columns: fetch(of_tables(&queries::key_columns)).await?,
        key_rules: fetch(of_tables(&queries::key_rules)).await?,
        checks: fetch(of_tables(&|filter| queries::checks(filter, version)).filter(|_| has_checks))
            .await?,
        partitions: fetch(of_tables(&queries::partitions)).await?,
        views: fetch(of_tables(&|filter| queries::views(filter, version)).filter(|_| definitions))
            .await?,
        triggers: fetch(
            scope
                .tables("event_object_table")
                .map(|filter| queries::triggers(&filter)),
        )
        .await?,
        routines: fetch(
            scope
                .filter("routine_name", routine)
                .map(|filter| queries::routines(&filter, definitions)),
        )
        .await?,
        parameters: fetch(
            scope
                .filter("specific_name", routine)
                .map(|filter| queries::parameters(&filter)),
        )
        .await?,
        events: fetch(
            scope
                .filter("event_name", |kind| kind == ObjectKind::Event)
                .map(|filter| queries::events(&filter)),
        )
        .await?,
        sequence_types: fetch(
            scope
                .tables("sequence_name")
                .filter(|_| types_known)
                .map(|filter| queries::sequences(&filter)),
        )
        .await?,
        schema_privileges: fetch(granted(Granted::Schema)).await?,
        table_privileges: fetch(granted(Granted::Table)).await?,
        column_privileges: fetch(granted(Granted::Column)).await?,
        // Last, so that what was dropped meanwhile isn't listed.
        tables: fetch(of_tables(&queries::tables)).await?,
        ..Contents::default()
    };
    let sequences = queries::sequence_details(&contents.tables);
    if !sequences.is_empty() {
        match session.fetch(&sequences.join(" union all ")).await {
            Ok(rows) => contents.sequences.push(rows),
            // One of them may be gone by now, or be closed to this user.
            Err(_) => {
                for sql in sequences {
                    contents.sequences.extend(session.fetch(&sql).await.ok());
                }
            }
        }
    }
    Ok(contents)
}
