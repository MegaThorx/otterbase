//! Finds out where an object is used: from foreign keys, and from the texts of
//! views and triggers.

use super::{dialect::RULES, introspect};
use crate::{QueryError, Session, catalog::*, dialect::mentions};

pub(super) async fn usages(
    session: &Session,
    object: &ObjectRef,
) -> Result<Vec<Usage>, QueryError> {
    let column = match (object.kind, &object.detail) {
        (ObjectKind::Column, Some(column)) => Some(column.as_str()),
        (ObjectKind::Relation(_), _) => None,
        _ => return Ok(Vec::new()),
    };
    // Only triggers of temporary tables could reach into another schema.
    let what = Introspect {
        schemas: Schemas::Named(vec![object.name.schema.clone()]),
        definitions: true,
        only: Some(ObjectRef::new(
            ObjectKind::Relation(RelationKind::Table),
            object.name.clone(),
        )),
        dependents: true,
        ..Introspect::default()
    };
    let catalog = introspect::introspect(session, &what).await?;
    let relations = catalog.schemas.iter().flat_map(|schema| &schema.relations);
    let mut usages = Vec::new();
    for relation in relations {
        in_relation(object, column, relation, &mut usages);
    }
    Ok(usages)
}

fn in_relation(
    object: &ObjectRef,
    column: Option<&str>,
    relation: &Relation,
    usages: &mut Vec<Usage>,
) {
    let name = ObjectName::new(object.name.schema.clone(), relation.name.clone());
    let is_own = name.name.eq_ignore_ascii_case(&object.name.name);
    let is_it = |other: &String| column.is_some_and(|column| column.eq_ignore_ascii_case(other));
    let names_it = |sql: &str| {
        column.is_some_and(|column| !mentions(sql, &RULES, column, None).is_empty())
    };
    let mut add = |kind, detail: &str, evidence: Evidence| {
        let object = ObjectRef::new(kind, name.clone());
        let object = match detail.is_empty() {
            true => object,
            false => object.with_detail(detail),
        };
        usages.push(Usage { object, evidence });
    };
    for key in &relation.foreign_keys {
        let refers = key.references.name.eq_ignore_ascii_case(&object.name.name)
            && (column.is_none() || key.referenced_columns.iter().any(is_it));
        if refers || is_own && key.columns.iter().any(is_it) {
            add(ObjectKind::ForeignKey, &key.name, Evidence::Dependency);
        }
    }
    if is_own {
        for check in &relation.constraints {
            if check.kind == ConstraintKind::Check && names_it(&check.definition) {
                add(ObjectKind::Constraint, &check.name, Evidence::Dependency);
            }
        }
        for index in &relation.indexes {
            let start = index.definition.find('(').unwrap_or_default();
            if index.columns.iter().flatten().any(is_it) || names_it(&index.definition[start..]) {
                add(ObjectKind::Index, &index.name, Evidence::Dependency);
            }
        }
        for other in &relation.columns {
            if let Generated::Stored(sql) | Generated::Virtual(sql) = &other.generated
                && names_it(sql)
            {
                add(ObjectKind::Column, &other.name, Evidence::Dependency);
            }
        }
    }
    // Lines of a text that name it, if the table is there as well.
    let lines = |sql: &str, own: bool| {
        let table = mentions(sql, &RULES, &object.name.name, Some(&object.name.schema));
        let found = match column {
            None => table,
            Some(_) if table.is_empty() && !own => Vec::new(),
            // Other tables in it can have such a column as well.
            Some(column) => mentions(sql, &RULES, column, None),
        };
        let mut found: Vec<_> = found.into_iter().map(|m| (m.line, m.text)).collect();
        // Twice on a line is one place to look at.
        found.dedup_by_key(|(line, _)| *line);
        found
    };
    if relation.kind == RelationKind::View && !is_own {
        let text = relation.source.as_deref().unwrap_or_default();
        let found = lines(text, false);
        match column {
            None if !found.is_empty() => add(
                ObjectKind::Relation(RelationKind::View),
                "",
                Evidence::Dependency,
            ),
            None => {}
            Some(_) => {
                for (line, text) in found {
                    let kind = ObjectKind::Relation(RelationKind::View);
                    add(kind, "", Evidence::Text { line, text });
                }
            }
        }
    }
    for trigger in &relation.triggers {
        for (line, text) in lines(&trigger.definition, is_own && column.is_some()) {
            add(
                ObjectKind::Trigger,
                &trigger.name,
                Evidence::Text { line, text },
            );
        }
    }
}
