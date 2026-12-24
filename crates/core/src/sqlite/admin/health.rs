use std::collections::HashSet;

use super::qualified;
use crate::{
    QueryError, Rows, Session,
    admin::{
        IndexHealth, IndexReport, MaintenanceReport, MaintenanceTarget, MaintenanceTask,
        TableHealth,
    },
    catalog::{Catalog, Introspect, ObjectName, Relation, RelationKind, Schemas},
    sqlite::{introspect::introspect, sizes::sizes},
};

async fn catalog(session: &Session) -> Result<Catalog, QueryError> {
    let what = Introspect {
        schemas: Schemas::User,
        definitions: true,
        ..Introspect::default()
    };
    introspect(session, &what).await
}

fn tables_of(catalog: &Catalog) -> impl Iterator<Item = (&str, &Relation)> {
    catalog.schemas.iter().flat_map(|schema| {
        let relations = schema.relations.iter();
        relations
            .filter(|it| it.kind == RelationKind::Table && it.extension.is_none())
            .map(|table| (schema.name.as_str(), table))
    })
}

pub async fn tables(session: &Session) -> Result<Vec<TableHealth>, QueryError> {
    let catalog = catalog(session).await?;
    let can_maintain = !session.is_read_only() && !session.server().is_protected;
    let mut found = Vec::new();
    for schema in &catalog.schemas {
        let sizes = sizes(session, &schema.name, None).await?;
        let analyzed: HashSet<String> = session
            .fetch(&format!(
                "select distinct tbl from {}.sqlite_stat1",
                super::quoted(&schema.name)
            ))
            .await
            .map(|rows| rows.iter().map(|row| row.text(0).to_owned()).collect())
            // Without any statistics there is no such table.
            .unwrap_or_default();
        for (_, table) in tables_of(&catalog).filter(|(owner, _)| *owner == schema.name) {
            let size = sizes.iter().find(|size| size.name == table.name);
            let has_index = !table.indexes.is_empty();
            let mut rows = size.and_then(|size| size.estimated_rows);
            if rows.is_none() {
                // What a virtual table has can't be seen from its pages.
                let sql = format!(
                    "select count(*) from {}",
                    super::qualified(&ObjectName::new(&schema.name, &table.name))
                );
                let counted = session.fetch(&sql).await.ok();
                rows = counted.and_then(|counted| counted.iter().next()?.parse(0));
            }
            found.push(TableHealth {
                name: ObjectName::new(&schema.name, &table.name),
                bytes: size.map(|size| size.table as f64),
                index_bytes: size.map(|size| size.indexes as f64),
                live_rows: rows.unwrap_or_default() as f64,
                // When it was isn't written down. Without an index there is
                // nothing to choose from, and so no need.
                hides_analyze: analyzed.contains(&table.name) || !has_index,
                can_maintain,
                ..TableHealth::default()
            });
        }
    }
    Ok(found)
}

pub async fn indexes(session: &Session) -> Result<IndexReport, QueryError> {
    let catalog = catalog(session).await?;
    let can_maintain = !session.is_read_only() && !session.server().is_protected;
    let mut found = Vec::new();
    for schema in &catalog.schemas {
        let sizes = sizes(session, &schema.name, None).await?;
        for (_, table) in tables_of(&catalog).filter(|(owner, _)| *owner == schema.name) {
            let size = sizes.iter().find(|size| size.name == table.name);
            let shape = |index: &crate::catalog::Index| {
                let keys: Vec<_> = index.keys.iter().map(|key| format!("{key:?}")).collect();
                (keys, index.predicate.clone())
            };
            for (ix, index) in table.indexes.iter().enumerate() {
                let is_needed = index.unique || index.primary;
                // Of two that are the same, the later one can go. One that
                // keeps rows apart does the work of both.
                let twin = table.indexes.iter().enumerate().find(|(other, it)| {
                    *other != ix
                        && !is_needed
                        && !index.keys.is_empty()
                        && shape(it) == shape(index)
                        && (it.unique || it.primary || *other < ix)
                });
                let bytes = size.and_then(|size| {
                    let own = size.index_sizes.iter().find(|own| own.name == index.name);
                    own.map(|own| own.bytes as f64)
                });
                let columns: Vec<_> = index.columns.iter().flatten().cloned().collect();
                found.push(IndexHealth {
                    name: ObjectName::new(&schema.name, &index.name),
                    table: table.name.clone(),
                    definition: match index.definition.is_empty() {
                        true => columns.join(", "),
                        false => index.definition.clone(),
                    },
                    bytes,
                    is_needed,
                    same_as: twin.map(|(_, twin)| twin.name.clone()),
                    can_maintain,
                    ..IndexHealth::default()
                });
            }
        }
    }
    Ok(IndexReport {
        indexes: found,
        ..IndexReport::default()
    })
}

pub fn statement(task: &MaintenanceTask, target: Option<&MaintenanceTarget>) -> Option<String> {
    let name = match target {
        None => None,
        Some(MaintenanceTarget::Tables(_)) => return None,
        Some(target) => target.name(),
    };
    let is_index = matches!(target, Some(MaintenanceTarget::Index(_)));
    let of = |word: &str| match name {
        Some(name) => format!("{word} {}", qualified(name)),
        None => word.to_owned(),
    };
    Some(match task {
        // Only the file as a whole.
        MaintenanceTask::Vacuum { analyze, .. } if name.is_none() => match analyze {
            true => "vacuum; analyze".into(),
            false => "vacuum".into(),
        },
        MaintenanceTask::Analyze => of("analyze"),
        MaintenanceTask::Reindex { .. } => of("reindex"),
        MaintenanceTask::Check { extended } if !is_index => {
            let pragma = |pragma: &str| match name {
                Some(name) => format!(
                    "pragma {}.{pragma}({})",
                    super::quoted(&name.schema),
                    super::literal(&name.name)
                ),
                None => format!("pragma {pragma}"),
            };
            let check = pragma(if *extended {
                "integrity_check"
            } else {
                "quick_check"
            });
            format!("{check}; {}", pragma("foreign_key_check"))
        }
        _ => return None,
    })
}

pub fn blocks(task: &MaintenanceTask) -> Option<&'static str> {
    match task {
        MaintenanceTask::Vacuum { .. } => Some(
            "The whole file is written anew. That needs free disk space for up to two copies, \
             and nobody else can write until it is done.",
        ),
        MaintenanceTask::Reindex { .. } => Some("Nobody else can write until this is done."),
        _ => None,
    }
}

/// Damage has one column, and `ok` if there is none. Rows that refer to
/// nothing have four: table, row, referenced table, and which key it is.
pub fn report(rows: &Rows) -> MaintenanceReport {
    let mut report = MaintenanceReport::default();
    for row in rows.iter() {
        report.problems.push(match rows.columns().len() {
            4 => {
                let of = match row.get(1) {
                    Some(number) => format!("Row {number} of"),
                    None => "A row of".to_owned(),
                };
                format!(
                    "{of} {} refers to a row of {} that isn't there.",
                    row.text(0),
                    row.text(2)
                )
            }
            1 if row.text(0) == "ok" => {
                report.notes.push("No damage was found.".into());
                continue;
            }
            1 => row.text(0).to_owned(),
            _ => continue,
        });
    }
    const SHOWN: usize = 20;
    let more = report.problems.len().saturating_sub(SHOWN);
    if more > 0 {
        report.problems.truncate(SHOWN);
        report.problems.push(format!("… and {more} more."));
    }
    report
}
