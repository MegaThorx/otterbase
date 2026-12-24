//! Reads the catalog from `information_schema`, with one query per kind of
//! object, and puts the pieces together off the network threads.

mod build;
mod queries;
mod repair;

use std::collections::BTreeMap;

use super::{
    ddl::{qualified_calls, references},
    dialect::MySqlDialect,
    usages,
};
use crate::{
    Dialect as _, QueryError, Row, Rows, ServerInfo, Session,
    catalog::{Catalog, Introspect, ObjectKind, ObjectName, ObjectRef, RelationKind, Schemas},
    data::TableDetails,
};
pub(super) use build::comment_clause;
use queries::Granted;
pub(super) use queries::SYSTEM;

/// How often to read everything until nothing changes meanwhile. What is
/// incomplete even then is left out.
const MAX_ATTEMPTS: u32 = 3;

/// The answers to [`queries`].
struct Answers {
    is_maria: bool,
    schemas: Rows,
    /// One for each schema if only some objects are read.
    contents: Vec<Contents>,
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
    /// `None` if this user may not read them.
    routine_privileges: Option<Rows>,
    events: Rows,
    sequence_types: Rows,
    sequences: Vec<Rows>,
    schema_privileges: Rows,
    table_privileges: Rows,
    column_privileges: Rows,
    repaired: repair::Repaired,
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
    only: Option<Vec<&'a ObjectRef>>,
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
            only: what.only.as_ref().map(|object| vec![object]),
        })
    }

    /// These objects, in one scope for each schema. MariaDB opens every table
    /// there is if a query is about more than one.
    fn of(objects: &'a [ObjectRef]) -> Vec<Self> {
        let mut scopes: BTreeMap<&str, Vec<&ObjectRef>> = BTreeMap::new();
        for object in objects {
            scopes.entry(&object.name.schema).or_default().push(object);
        }
        let scopes = scopes.into_iter().map(|(schema, objects)| Self {
            schemas: format!("= {}", MySqlDialect.quote_literal(schema)),
            only: Some(objects),
        });
        scopes.collect()
    }

    /// What stands behind the name of a schema, or `None` if there is nothing
    /// to read. `column` holds the names of the objects.
    fn filter(&self, column: &str, holds: impl Fn(ObjectKind) -> bool) -> Option<String> {
        let Some(objects) = &self.only else {
            return Some(self.schemas.clone());
        };
        let names = objects.iter().filter(|object| holds(object.kind));
        let names: Vec<_> = names
            .map(|object| MySqlDialect.quote_literal(&object.name.name))
            .collect();
        match names.as_slice() {
            [] => None,
            [name] => Some(format!("{} and {column} = {name}", self.schemas)),
            _ => Some(format!(
                "{} and {column} in ({})",
                self.schemas,
                names.join(", ")
            )),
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
    let objects = match &what.only {
        Some(object) if what.dependents => {
            let mut found = dependents(session, object).await?;
            if what.mentions {
                Box::pin(mentions(session, object, &mut found)).await?;
            }
            found
        }
        _ => Vec::new(),
    };
    let scopes = match objects.is_empty() {
        true => Scope::new(what).into_iter().collect(),
        false => Scope::of(&objects),
    };
    let mut all = Vec::with_capacity(scopes.len());
    for scope in &scopes {
        let mut attempt = 1;
        all.push(loop {
            let contents = contents(session, version, scope, what.definitions).await?;
            // A table that somebody drops and creates again meanwhile can
            // be there in one answer and gone in the next.
            if attempt == MAX_ATTEMPTS || build::incomplete(&contents).is_empty() {
                break contents;
            }
            attempt += 1;
        });
    }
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
        contents: all,
        roles,
    };
    let wanted = what.schemas.clone();
    tokio::task::spawn_blocking(move || build::catalog(&answers, &wanted))
        .await
        .map_err(|_| QueryError::new("The catalog couldn't be read."))
}

/// The object, the tables with foreign keys to it, and the views that need it,
/// also through other views.
async fn dependents(session: &Session, object: &ObjectRef) -> Result<Vec<ObjectRef>, QueryError> {
    let mut found = vec![object.clone()];
    let literal = |text: &str| MySqlDialect.quote_literal(text);
    if matches!(object.kind, ObjectKind::Relation(_)) || object.kind.is_part() {
        let (schema, name) = (literal(&object.name.schema), literal(&object.name.name));
        for row in session
            .fetch(&queries::references(&schema, &name))
            .await?
            .iter()
        {
            let kind = ObjectKind::Relation(RelationKind::Table);
            let table = ObjectRef::new(kind, ObjectName::new(row.text(0), row.text(1)));
            if !found.iter().any(|other| other.name == table.name) {
                found.push(table);
            }
        }
    }
    let mut open = vec![object.clone()];
    while !open.is_empty() {
        let names = open.iter().map(|object| {
            let name = literal(&object.name.name.to_lowercase());
            format!("locate({name}, lower(view_definition)) > 0")
        });
        let names: Vec<_> = names.collect();
        let views = session
            .fetch(&queries::views_with(&names.join(" or ")))
            .await?;
        let mut next = Vec::new();
        for row in views.iter() {
            let query = qualified_calls(row.text(2), row.text(0));
            let needs = references(&query);
            let is_routine = |kind| matches!(kind, ObjectKind::Routine(_));
            let needs_it = needs.iter().any(|need| {
                open.iter().any(|object| {
                    need.name == object.name && is_routine(need.kind) == is_routine(object.kind)
                })
            });
            let kind = ObjectKind::Relation(RelationKind::View);
            let view = ObjectRef::new(kind, ObjectName::new(row.text(0), row.text(1)));
            let is_known = found
                .iter()
                .any(|other| other.name == view.name && !is_routine(other.kind));
            if needs_it && !is_known {
                found.push(view.clone());
                next.push(view);
            }
        }
        open = next;
    }
    Ok(found)
}

/// Everything else that names the object. A part stands for its table.
async fn mentions(
    session: &Session,
    object: &ObjectRef,
    found: &mut Vec<ObjectRef>,
) -> Result<(), QueryError> {
    for usage in usages::usages(session, object).await? {
        let user = match usage.object.kind.is_part() {
            true => {
                let kind = ObjectKind::Relation(RelationKind::Table);
                ObjectRef::new(kind, usage.object.name)
            }
            false => usage.object,
        };
        let is_table = |kind: ObjectKind| matches!(kind, ObjectKind::Relation(_)) || kind.is_part();
        let is_known = found.iter().any(|other| {
            let same_kind = other.kind == user.kind || is_table(other.kind) && is_table(user.kind);
            same_kind && other.name == user.name
        });
        if !is_known {
            found.push(user);
        }
    }
    Ok(())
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
        routine_privileges: match scope.filter("routine_name", routine) {
            Some(filter) if definitions => {
                // Only administrators may read these.
                session
                    .fetch(&queries::routine_privileges(&filter))
                    .await
                    .ok()
            }
            _ => Some(Rows::default()),
        },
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
    if definitions && !version.is_maria {
        let all = &mut contents.repaired;
        let of_routine = |row: Row<'_>| match row.text(2) {
            "PROCEDURE" => "procedure",
            _ => "function",
        };
        repair::repair(session, &contents.triggers, [0, 2, 5], |_| "trigger", all).await;
        repair::repair(session, &contents.routines, [0, 1, 9], of_routine, all).await;
        repair::repair(session, &contents.events, [0, 1, 12], |_| "event", all).await;
    }
    Ok(contents)
}
