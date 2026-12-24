//! Finds out where an object is used: from foreign keys, from the queries of
//! views, which the server writes in full, and from the text of routines,
//! triggers, and events, which it doesn't look into.

use super::{
    ddl::{qualified_calls, references},
    dialect::{MySqlDialect, RULES},
    introspect::{self, SYSTEM},
};
use crate::{
    Dialect as _, QueryError, Rows, Session,
    catalog::*,
    dialect::{Mention, mentions},
};

pub(super) async fn usages(
    session: &Session,
    object: &ObjectRef,
) -> Result<Vec<Usage>, QueryError> {
    let name = &object.name.name;
    let column = match (object.kind, &object.detail) {
        (ObjectKind::Column, Some(column)) => Some(column.as_str()),
        (ObjectKind::Relation(_) | ObjectKind::Routine(_) | ObjectKind::Sequence, _) => None,
        _ => return Ok(Vec::new()),
    };
    let mut usages = Vec::new();
    if !matches!(object.kind, ObjectKind::Routine(_)) {
        foreign_keys(session, object, column, &mut usages).await?;
    }
    if let Some(column) = column {
        own_parts(session, object, column, &mut usages).await?;
    }
    if object.kind == ObjectKind::Sequence {
        defaults(session, object, &mut usages).await?;
    }

    let holds = |text: &str| {
        let contains = |name: &str| {
            let name = MySqlDialect.quote_literal(&name.to_lowercase());
            format!("locate({name}, lower({text})) > 0")
        };
        contains(column.unwrap_or(name))
    };
    let views = format!(
        "select table_schema, table_name, view_definition from information_schema.views \
         where table_schema not in ({SYSTEM}) and {} order by 1, 2",
        holds("view_definition")
    );
    for row in session.fetch(&views).await?.iter() {
        let query = &qualified_calls(row.text(2), row.text(0));
        let mut needs = references(query).into_iter();
        let is_routine = |kind| matches!(kind, ObjectKind::Routine(_));
        if !needs.any(|other| {
            is_routine(other.kind) == is_routine(object.kind) && is_same(&other.name, &object.name)
        }) {
            continue;
        }
        let kind = ObjectKind::Relation(RelationKind::View);
        let view = ObjectRef::new(kind, ObjectName::new(row.text(0), row.text(1)));
        let evidence = match column {
            None => Some(Evidence::Dependency),
            // Other tables of the view can have such a column as well.
            Some(column) => {
                let found = mentions(query, &RULES, column, None);
                found.first().map(|mention| Evidence::Text {
                    line: mention.line,
                    text: surroundings(query, mention),
                })
            }
        };
        usages.extend(evidence.map(|evidence| Usage {
            object: view,
            evidence,
        }));
    }

    let routines = format!(
        "select routine_schema, routine_name, routine_type, routine_definition \
         from information_schema.routines \
         where routine_schema not in ({SYSTEM}) and routine_type in ('FUNCTION', 'PROCEDURE') \
         and {} order by 1, 2, 3",
        holds("routine_definition")
    );
    for row in session.fetch(&routines).await?.iter() {
        let found = in_body(session, object, column, row.text(0), None, row.text(3));
        if found.is_empty() {
            continue;
        }
        let kind = match row.text(2) {
            "PROCEDURE" => RoutineKind::Procedure,
            _ => RoutineKind::Function,
        };
        let name = ObjectName::new(row.text(0), row.text(1));
        let signature = signature(session, &name, row.text(2)).await?;
        let routine = ObjectRef::new(ObjectKind::Routine(kind), name).with_detail(signature);
        if routine.kind != object.kind || !is_same(&routine.name, &object.name) {
            push(&mut usages, &routine, found);
        }
    }

    let triggers = format!(
        "select event_object_schema, event_object_table, trigger_name, action_statement \
         from information_schema.triggers \
         where trigger_schema not in ({SYSTEM}) and {} order by 1, 2, 3",
        holds("action_statement")
    );
    for row in session.fetch(&triggers).await?.iter() {
        let table = ObjectName::new(row.text(0), row.text(1));
        let found = in_body(
            session,
            object,
            column,
            row.text(0),
            Some(&table),
            row.text(3),
        );
        let trigger = ObjectRef::new(ObjectKind::Trigger, table).with_detail(row.text(2));
        push(&mut usages, &trigger, found);
    }

    let events = format!(
        "select event_schema, event_name, event_definition from information_schema.events \
         where event_schema not in ({SYSTEM}) and {} order by 1, 2",
        holds("event_definition")
    );
    for row in session.fetch(&events).await?.iter() {
        let found = in_body(session, object, column, row.text(0), None, row.text(2));
        let event = ObjectName::new(row.text(0), row.text(1));
        push(
            &mut usages,
            &ObjectRef::new(ObjectKind::Event, event),
            found,
        );
    }
    Ok(usages)
}

/// Some servers don't tell upper case from lower case.
fn is_same(a: &ObjectName, b: &ObjectName) -> bool {
    a.schema.eq_ignore_ascii_case(&b.schema) && a.name.eq_ignore_ascii_case(&b.name)
}

fn dependency(object: ObjectRef) -> Usage {
    Usage {
        object,
        evidence: Evidence::Dependency,
    }
}

async fn foreign_keys(
    session: &Session,
    object: &ObjectRef,
    column: Option<&str>,
    usages: &mut Vec<Usage>,
) -> Result<(), QueryError> {
    let column = column.map_or("true".to_owned(), |column| {
        let column = MySqlDialect.quote_literal(column);
        format!("referenced_column_name = {column}")
    });
    let rows = session
        .fetch(&format!(
            "select distinct table_schema, table_name, constraint_name \
             from information_schema.key_column_usage \
             where referenced_table_schema = {} and referenced_table_name = {} and {column} \
             order by 1, 2, 3",
            MySqlDialect.quote_literal(&object.name.schema),
            MySqlDialect.quote_literal(&object.name.name),
        ))
        .await?;
    usages.extend(rows.iter().map(|row| {
        let table = ObjectName::new(row.text(0), row.text(1));
        dependency(ObjectRef::new(ObjectKind::ForeignKey, table).with_detail(row.text(2)))
    }));
    Ok(())
}

/// What in its own table needs a column.
async fn own_parts(
    session: &Session,
    object: &ObjectRef,
    column: &str,
    usages: &mut Vec<Usage>,
) -> Result<(), QueryError> {
    let catalog = introspect::introspect(session, &Introspect::object(object)).await?;
    let Some(table) = catalog.relation(&object.name) else {
        return Ok(());
    };
    let mut add = |kind, name: &str| {
        let part = ObjectRef::new(kind, object.name.clone()).with_detail(name);
        usages.push(dependency(part));
    };
    let is_it = |other: &String| other == column;
    let names_it = |sql: &str| !mentions(sql, &RULES, column, None).is_empty();
    for key in &table.foreign_keys {
        if key.columns.iter().any(is_it) {
            add(ObjectKind::ForeignKey, &key.name);
        }
    }
    for constraint in &table.constraints {
        if constraint.kind == ConstraintKind::Check && names_it(&constraint.definition) {
            add(ObjectKind::Constraint, &constraint.name);
        }
    }
    for index in &table.indexes {
        // The columns of an expression are only in its text.
        let expressions = index.definition.find('(').unwrap_or_default();
        if index.columns.iter().flatten().any(is_it)
            || index.columns.contains(&None) && names_it(&index.definition[expressions..])
        {
            add(ObjectKind::Index, &index.name);
        }
    }
    for other in &table.columns {
        if let Generated::Stored(expression) | Generated::Virtual(expression) = &other.generated
            && names_it(expression)
        {
            add(ObjectKind::Column, &other.name);
        }
    }
    Ok(())
}

/// Columns that take their values from a sequence.
async fn defaults(
    session: &Session,
    object: &ObjectRef,
    usages: &mut Vec<Usage>,
) -> Result<(), QueryError> {
    let rows: Rows = session
        .fetch(&format!(
            "select table_schema, table_name, column_name, column_default \
             from information_schema.columns \
             where table_schema not in ({SYSTEM}) and locate({}, column_default) > 0 \
             order by 1, 2, 3",
            MySqlDialect.quote_literal(&object.name.name)
        ))
        .await?;
    for row in rows.iter() {
        if references(row.text(3))
            .iter()
            .any(|other| is_same(&other.name, &object.name))
        {
            let table = ObjectName::new(row.text(0), row.text(1));
            let column = ObjectRef::new(ObjectKind::Column, table).with_detail(row.text(2));
            usages.push(dependency(column));
        }
    }
    Ok(())
}

/// The types of the arguments, as the catalog has them.
async fn signature(
    session: &Session,
    name: &ObjectName,
    routine_type: &str,
) -> Result<String, QueryError> {
    let rows = session
        .fetch(&format!(
            "select dtd_identifier from information_schema.parameters \
             where specific_schema = {} and specific_name = {} and routine_type = {} \
             and ordinal_position > 0 order by ordinal_position",
            MySqlDialect.quote_literal(&name.schema),
            MySqlDialect.quote_literal(&name.name),
            MySqlDialect.quote_literal(routine_type),
        ))
        .await?;
    let types: Vec<_> = rows.iter().map(|row| row.text(0).to_owned()).collect();
    Ok(types.join(", "))
}

/// Where a body in this schema names the object. `table` is the one that a
/// trigger is on.
fn in_body(
    session: &Session,
    object: &ObjectRef,
    column: Option<&str>,
    schema: &str,
    table: Option<&ObjectName>,
    body: &str,
) -> Vec<Mention> {
    let mut found = mentions(body, &RULES, &object.name.name, Some(&object.name.schema));
    if session.server().exact_table_names && !matches!(object.kind, ObjectKind::Routine(_)) {
        found.retain(|mention| {
            body[mention.range.clone()].trim_matches(['`', '"']) == object.name.name.as_str()
        });
    }
    if !schema.eq_ignore_ascii_case(&object.name.schema) {
        // A name alone means something in the schema of the body.
        found.retain(|mention| {
            // In a string, the quote before a name isn't part of the mention.
            let before = &body[..mention.range.start];
            let before = before.strip_suffix('`').unwrap_or(before);
            before.trim_end().ends_with('.')
        });
    }
    match column {
        None => found,
        // A trigger has `new.name` for the column of its own table.
        Some(column) if !found.is_empty() || table == Some(&object.name) => {
            mentions(body, &RULES, column, None)
        }
        Some(_) => Vec::new(),
    }
}

fn push(usages: &mut Vec<Usage>, object: &ObjectRef, found: Vec<Mention>) {
    let mut last = 0;
    for mention in found {
        // Twice on a line is one place to look at.
        if mention.line != std::mem::replace(&mut last, mention.line) {
            usages.push(Usage {
                object: object.clone(),
                evidence: Evidence::Text {
                    line: mention.line,
                    text: mention.text,
                },
            });
        }
    }
}

/// A few words around it, since the server writes a query as one long line.
fn surroundings(query: &str, mention: &Mention) -> String {
    const EACH_SIDE: usize = 60;
    let start = query.floor_char_boundary(mention.range.start.saturating_sub(EACH_SIDE));
    let end = query.ceil_char_boundary((mention.range.end + EACH_SIDE).min(query.len()));
    let before = if start > 0 { "…" } else { "" };
    let after = if end < query.len() { "…" } else { "" };
    format!("{before}{}{after}", query[start..end].trim())
}
