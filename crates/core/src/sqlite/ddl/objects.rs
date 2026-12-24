//! Whole statements for each kind of object.

use super::{Dialect as _, SqliteDialect, text};
use crate::{
    catalog::*,
    ddl::{Script, Step, TextHeader},
    sqlite::{
        definition::{HeadText, created, same_sql},
        introspect::quoted_list,
    },
};

/// The schema of the file itself.
pub const MAIN: &str = "main";

/// A name as SQL, with its schema only where that isn't the usual one.
pub fn name(schema: &str, name: &str) -> String {
    let name = SqliteDialect.identifier(name);
    match schema.is_empty() || schema == MAIN {
        true => name,
        false => format!("{}.{name}", SqliteDialect.identifier(schema)),
    }
}

/// SQLite keeps definitions without the schema. This puts it back.
pub fn placed(sql: &str, schema: &str) -> String {
    let Some(created) = created(sql).filter(|_| !schema.is_empty() && schema != MAIN) else {
        return sql.to_owned();
    };
    let mut text = sql.to_owned();
    text.replace_range(created.range, &name(schema, &created.name));
    text
}

/// The same statement for another name.
pub fn renamed(sql: &str, name: &str) -> String {
    let mut text = sql.to_owned();
    if let Some(created) = created(sql) {
        text.replace_range(created.range, name);
    }
    text
}

fn create_view(name: &str, view: &Relation) -> String {
    let definition = view.definition.as_deref().unwrap_or_default();
    if let Some(source) = &view.source
        && let Some(head) = HeadText::read(source)
        && same_sql(&source[head.body..], definition)
    {
        return renamed(source, name);
    }
    // Names of its columns that the query doesn't give them.
    let columns = match view.columns.is_empty() {
        true => String::new(),
        false => {
            let names: Vec<_> = view.columns.iter().map(|c| c.name.clone()).collect();
            format!(" ({})", quoted_list(&names))
        }
    };
    let query = definition.trim().trim_end_matches(';');
    format!("CREATE VIEW {name}{columns} AS\n{query}")
}

/// `name` is SQL.
pub fn create_relation(name: &str, relation: &Relation) -> String {
    match (relation.kind, &relation.access_method, &relation.source) {
        (RelationKind::View | RelationKind::MaterializedView, ..) => create_view(name, relation),
        (_, Some(_), Some(source)) => renamed(source, name),
        (_, Some(module), None) => format!("CREATE VIRTUAL TABLE {name} USING {module}"),
        _ => text::create(name, relation),
    }
}

pub fn index(table: &ObjectName, index: &Index) -> String {
    let keys: Vec<_> = index.keys.iter().map(index_key).collect();
    let unique = if index.unique { "UNIQUE " } else { "" };
    let own = match index.name.trim().is_empty() {
        // SQLite doesn't make up any.
        true => {
            let columns = index.columns.iter().flatten().cloned();
            let parts = std::iter::once(table.name.clone()).chain(columns);
            format!("{}_idx", parts.collect::<Vec<_>>().join("_"))
        }
        false => index.name.clone(),
    };
    let mut sql = format!(
        "CREATE {unique}INDEX {} ON {} ({})",
        SqliteDialect.identifier(&own),
        SqliteDialect.identifier(&table.name),
        keys.join(", ")
    );
    if let Some(predicate) = &index.predicate
        && !predicate.trim().is_empty()
    {
        sql.push_str(&format!(" WHERE {predicate}"));
    }
    sql
}

pub fn index_key(key: &IndexKey) -> String {
    let mut sql = key.expression.clone();
    if let Some(collation) = &key.collation {
        sql.push_str(&format!(" COLLATE {}", SqliteDialect.identifier(collation)));
    }
    if key.descending {
        sql.push_str(" DESC");
    }
    sql
}

/// The text of an index or trigger, which goes by `own` now.
pub fn definition(sql: &str, own: &str, schema: &str) -> String {
    match created(sql) {
        Some(created) if created.name != own => renamed(sql, &name(schema, own)),
        _ => placed(sql, schema),
    }
}

/// The table itself goes first, then its indexes, and its triggers last.
pub fn create(schema: &str, relation: &Relation) -> Vec<Step> {
    let object = ObjectRef::new(
        ObjectKind::Relation(relation.kind),
        ObjectName::new(schema, relation.name.clone()),
    );
    let mut steps = vec![Step {
        sql: create_relation(&name(schema, &relation.name), relation),
        object,
    }];
    steps.extend(indexes(schema, relation));
    steps.extend(triggers(schema, relation));
    steps
}

pub fn part(schema: &str, relation: &Relation, kind: ObjectKind, part: &str) -> ObjectRef {
    ObjectRef::new(kind, ObjectName::new(schema, relation.name.clone())).with_detail(part)
}

pub fn indexes(schema: &str, relation: &Relation) -> Vec<Step> {
    let own = relation.indexes.iter().filter(|index| !index.constraint);
    let steps = own.map(|index| Step {
        object: part(schema, relation, ObjectKind::Index, &index.name),
        sql: definition(&index.definition, &index.name, schema),
    });
    steps.collect()
}

pub fn triggers(schema: &str, relation: &Relation) -> Vec<Step> {
    let steps = relation.triggers.iter().map(|trigger| Step {
        object: part(schema, relation, ObjectKind::Trigger, &trigger.name),
        sql: definition(&trigger.definition, &trigger.name, schema),
    });
    steps.collect()
}

/// Everything of the user's. References are only looked at when rows come,
/// and views when they are used, so any order works.
pub fn create_all(catalog: &Catalog) -> Script {
    let mut steps = Vec::new();
    for schema in catalog.schemas.iter() {
        let own = || schema.relations.iter().filter(|r| r.extension.is_none());
        let of = |kind: RelationKind| own().filter(move |relation| relation.kind == kind);
        for relation in of(RelationKind::Table).chain(of(RelationKind::View)) {
            let mut own = create(&schema.name, relation);
            own.retain(|step| step.object.kind != ObjectKind::Trigger);
            steps.extend(own);
        }
        steps.extend(own().flat_map(|relation| triggers(&schema.name, relation)));
    }
    Script {
        steps,
        delimiter: None,
    }
}

pub fn drop(object: &ObjectRef) -> String {
    let schema = &object.name.schema;
    let detail = object.detail.as_deref().unwrap_or_default();
    let own = || name(schema, &object.name.name);
    let table = || format!("ALTER TABLE {} DROP", own());
    let detail_name = || SqliteDialect.identifier(detail);
    match object.kind {
        ObjectKind::Relation(RelationKind::View | RelationKind::MaterializedView) => {
            format!("DROP VIEW {}", own())
        }
        ObjectKind::Index => format!("DROP INDEX {}", name(schema, detail)),
        ObjectKind::Trigger => format!("DROP TRIGGER {}", name(schema, detail)),
        ObjectKind::Column => format!("{} COLUMN {}", table(), detail_name()),
        ObjectKind::Constraint | ObjectKind::ForeignKey => {
            format!("{} CONSTRAINT {}", table(), detail_name())
        }
        ObjectKind::Schema => format!("DETACH DATABASE {}", SqliteDialect.identifier(schema)),
        _ => format!("DROP TABLE {}", own()),
    }
}

pub fn text_header(sql: &str) -> Option<TextHeader> {
    let head = HeadText::read(sql)?;
    let schema = head.schema.clone().unwrap_or_default();
    let plain = |range: std::ops::Range<usize>| crate::sqlite::dialect::unquoted(&sql[range]);
    let own = plain(head.name.clone());
    let object = match &head.table {
        Some(table) => {
            let table = ObjectName::new(schema, plain(table.clone()));
            ObjectRef::new(ObjectKind::Trigger, table).with_detail(own)
        }
        None => {
            let kind = ObjectKind::Relation(RelationKind::View);
            ObjectRef::new(kind, ObjectName::new(schema, own))
        }
    };
    let start = sql.len() - sql.trim_start().len();
    Some(TextHeader {
        object,
        replace_at: start + "create".len(),
        or_replace: false,
    })
}
