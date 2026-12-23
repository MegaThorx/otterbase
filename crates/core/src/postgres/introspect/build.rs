use std::{collections::HashMap, sync::Arc};

use super::{Answers, Contents, Server};
use crate::{
    Dialect as _, Row, Rows,
    catalog::*,
    data::{Reference, TableDetails},
    postgres::{columns::category_of, dialect::PostgresDialect},
};

pub(super) fn catalog(answers: &Answers, wanted: &Schemas) -> Catalog {
    let schemas = answers.schemas.iter().map(|row| {
        let name = row.text(1).to_owned();
        let system = row.bool(4);
        Schema {
            id: row.parse(0).unwrap_or_default(),
            owner: row.text(2).to_owned(),
            comment: row.string(3),
            system,
            loaded: match wanted {
                Schemas::None => false,
                Schemas::User => !system,
                Schemas::Named(names) => names.contains(&name),
            },
            name,
            ..Schema::default()
        }
    });
    let mut schemas: Vec<_> = schemas.collect();
    schemas.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(contents) = &answers.contents {
        fill(&mut schemas, contents);
    }
    Catalog {
        schemas: schemas.into_iter().map(Arc::new).collect(),
        server: answers.server.as_ref().map(|rows| Arc::new(server(rows))),
    }
}

fn fill(schemas: &mut [Schema], contents: &Contents) {
    let places: HashMap<String, usize> = schemas
        .iter()
        .enumerate()
        .map(|(ix, schema)| (schema.name.clone(), ix))
        .collect();
    let mut add = |name: &str, add: &mut dyn FnMut(&mut Schema)| {
        // A schema created since the list was read is left for the next time.
        if let Some(ix) = places.get(name) {
            add(&mut schemas[*ix]);
        }
    };

    let mut relations = relations(contents);
    for row in contents.relations.iter() {
        if let Some(relation) = row.parse::<u32>(1).and_then(|id| relations.remove(&id)) {
            add(row.text(0), &mut |schema| {
                schema.relations.push(relation.clone());
            });
        }
    }
    for row in contents.routines.iter() {
        add(row.text(0), &mut |schema| {
            schema.routines.push(routine(row))
        });
    }
    for row in contents.sequences.iter() {
        add(row.text(0), &mut |schema| {
            schema.sequences.push(sequence(row));
        });
    }
    for row in contents.types.iter() {
        add(row.text(0), &mut |schema| schema.types.push(data_type(row)));
    }
    for schema in schemas {
        schema.relations.sort_by(|a, b| a.name.cmp(&b.name));
        schema
            .routines
            .sort_by(|a, b| (&a.name, &a.signature).cmp(&(&b.name, &b.signature)));
        schema.sequences.sort_by(|a, b| a.name.cmp(&b.name));
        schema.types.sort_by(|a, b| a.name.cmp(&b.name));
    }
}

/// The answers to the queries about one table.
pub(super) struct TableParts {
    pub relations: Rows,
    pub columns: Rows,
    pub constraints: Rows,
    pub indexes: Rows,
    pub keys: Rows,
    pub references: Rows,
    pub column_details: Rows,
    pub privileges: Rows,
}

pub(super) fn table(name: &ObjectName, parts: TableParts) -> Option<TableDetails> {
    let contents = Contents {
        relations: parts.relations,
        columns: parts.columns,
        constraints: parts.constraints,
        indexes: parts.indexes,
        ..Contents::default()
    };
    let relation = relations(&contents).into_values().next()?;
    let mut details = TableDetails {
        name: name.clone(),
        relation,
        keys: parts.keys.iter().map(|row| array(row.text(0))).collect(),
        ..TableDetails::default()
    };
    details.referenced_by = parts
        .references
        .iter()
        .map(|row| Reference {
            table: ObjectName::new(row.text(13), row.text(14)),
            key: foreign_key(row),
        })
        .collect();
    details
        .referenced_by
        .sort_by(|a, b| (&a.table, &a.key.name).cmp(&(&b.table, &b.key.name)));
    for row in parts.column_details.iter() {
        if row.bool(1) {
            details.may_update.insert(row.text(0).to_owned());
        }
        if let Some(labels) = row.get(2) {
            details.labels.insert(row.text(0).to_owned(), array(labels));
        }
    }
    if let Some(row) = parts.privileges.iter().next() {
        details.may_insert = row.bool(0);
        details.may_delete = row.bool(1);
    }
    Some(details)
}

/// Every relation with its parts, by id.
fn relations(contents: &Contents) -> HashMap<u32, Relation> {
    let mut relations: HashMap<u32, Relation> = contents
        .relations
        .iter()
        .map(relation)
        .map(|relation| (relation.id, relation))
        .collect();
    let mut each = |rows: &crate::Rows, add: &dyn Fn(&mut Relation, Row<'_>)| {
        for row in rows.iter() {
            let relation = row.parse::<u32>(0).and_then(|id| relations.get_mut(&id));
            if let Some(relation) = relation {
                add(relation, row);
            }
        }
    };
    each(&contents.columns, &|relation, row| {
        relation.columns.push(column(row));
    });
    each(&contents.constraints, &|relation, row| match row.text(2) {
        "f" => relation.foreign_keys.push(foreign_key(row)),
        _ => relation.constraints.push(constraint(row)),
    });
    each(&contents.indexes, &|relation, row| {
        let index = index(row, relation);
        relation.indexes.push(index);
    });
    each(&contents.triggers, &|relation, row| {
        relation.triggers.push(trigger(row));
    });
    each(&contents.policies, &|relation, row| {
        relation.policies.push(policy(row));
    });
    for relation in relations.values_mut() {
        relation.constraints.sort_by(|a, b| a.name.cmp(&b.name));
        relation.foreign_keys.sort_by(|a, b| a.name.cmp(&b.name));
        relation.indexes.sort_by(|a, b| a.name.cmp(&b.name));
        relation.triggers.sort_by(|a, b| a.name.cmp(&b.name));
        relation.policies.sort_by(|a, b| a.name.cmp(&b.name));
    }
    relations
}

fn relation(row: Row<'_>) -> Relation {
    Relation {
        id: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        kind: match row.text(3) {
            "p" => RelationKind::PartitionedTable,
            "v" => RelationKind::View,
            "m" => RelationKind::MaterializedView,
            "f" => RelationKind::ForeignTable,
            _ => RelationKind::Table,
        },
        owner: row.text(4).to_owned(),
        comment: row.string(5),
        row_security: row.bool(6),
        partition_key: row.string(7),
        partition_of: row.get(10).map(|bound| Partition {
            parent: ObjectName::new(row.text(8), row.text(9)),
            bound: bound.to_owned(),
        }),
        estimated_rows: row.parse(11),
        definition: row.string(12),
        ..Relation::default()
    }
}

fn column(row: Row<'_>) -> Column {
    let type_name = row.text(3).to_owned();
    let expression = row.string(8);
    let (generated, default) = match (row.text(9), row.text(10), expression) {
        ("a", _, default) => (Generated::IdentityAlways, default),
        ("d", _, default) => (Generated::IdentityByDefault, default),
        (_, "s", Some(expression)) => (Generated::Stored(expression), None),
        (_, "v", Some(expression)) => (Generated::Virtual(expression), None),
        (_, _, default) => (Generated::No, default),
    };
    Column {
        number: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        category: category_of(&type_name, row.text(5), row.text(6)),
        type_name,
        type_id: row.parse(4).unwrap_or_default(),
        nullable: row.bool(7),
        default,
        generated,
        collation: row.string(11),
        comment: row.string(12),
    }
}

fn constraint(row: Row<'_>) -> Constraint {
    Constraint {
        name: row.text(1).to_owned(),
        kind: match row.text(2) {
            "p" => ConstraintKind::PrimaryKey,
            "u" => ConstraintKind::Unique,
            "x" => ConstraintKind::Exclusion,
            _ => ConstraintKind::Check,
        },
        columns: array(row.text(3)),
        definition: row.text(4).to_owned(),
        deferrable: row.bool(5),
        initially_deferred: row.bool(6),
        validated: row.bool(7),
    }
}

fn foreign_key(row: Row<'_>) -> ForeignKey {
    ForeignKey {
        name: row.text(1).to_owned(),
        columns: array(row.text(3)),
        definition: row.text(4).to_owned(),
        deferrable: row.bool(5),
        initially_deferred: row.bool(6),
        validated: row.bool(7),
        references: ObjectName::new(row.text(8), row.text(9)),
        referenced_columns: array(row.text(10)),
        on_update: action(row.text(11)),
        on_delete: action(row.text(12)),
    }
}

fn action(code: &str) -> ForeignKeyAction {
    match code {
        "r" => ForeignKeyAction::Restrict,
        "c" => ForeignKeyAction::Cascade,
        "n" => ForeignKeyAction::SetNull,
        "d" => ForeignKeyAction::SetDefault,
        _ => ForeignKeyAction::NoAction,
    }
}

fn index(row: Row<'_>, relation: &Relation) -> Index {
    let mut columns: Vec<Option<String>> = row
        .text(7)
        .split_whitespace()
        .map(|number| {
            let column = relation.column_by_number(number.parse().ok()?)?;
            Some(column.name.clone())
        })
        .collect();
    let keys = row.parse::<usize>(8).unwrap_or(columns.len());
    let included = columns.split_off(keys.min(columns.len()));
    Index {
        id: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        method: row.text(3).to_owned(),
        unique: row.bool(4),
        primary: row.bool(5),
        valid: row.bool(6),
        columns,
        included: included.into_iter().flatten().collect(),
        definition: row.text(9).to_owned(),
    }
}

fn trigger(row: Row<'_>) -> Trigger {
    Trigger {
        name: row.text(1).to_owned(),
        enabled: row.bool(2),
        function: ObjectName::new(row.text(3), row.text(4)),
        definition: row.text(5).to_owned(),
    }
}

fn policy(row: Row<'_>) -> Policy {
    Policy {
        name: row.text(1).to_owned(),
        command: row.text(2).to_owned(),
        permissive: row.bool(3),
        roles: array(row.text(4)),
        using: row.string(5),
        check: row.string(6),
    }
}

fn routine(row: Row<'_>) -> Routine {
    Routine {
        id: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        kind: match row.text(3) {
            "p" => RoutineKind::Procedure,
            "a" => RoutineKind::Aggregate,
            "w" => RoutineKind::Window,
            _ => RoutineKind::Function,
        },
        owner: row.text(4).to_owned(),
        arguments: row.text(5).to_owned(),
        signature: row.text(6).to_owned(),
        returns: row.string(7),
        language: row.text(8).to_owned(),
        comment: row.string(9),
        definition: row.string(10),
    }
}

fn sequence(row: Row<'_>) -> Sequence {
    let number = |column| row.parse(column).unwrap_or_default();
    Sequence {
        id: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        owner: row.text(3).to_owned(),
        type_name: row.text(4).to_owned(),
        start: number(5),
        min: number(6),
        max: number(7),
        increment: number(8),
        cache: number(9),
        cycles: row.bool(10),
        owned_by: row.get(13).map(|column| {
            (
                ObjectName::new(row.text(11), row.text(12)),
                column.to_owned(),
            )
        }),
        comment: row.string(14),
    }
}

fn data_type(row: Row<'_>) -> DataType {
    let fields = array(row.text(7)).into_iter().zip(array(row.text(8)));
    DataType {
        id: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        kind: match row.text(3) {
            "e" => DataTypeKind::Enum,
            "c" => DataTypeKind::Composite,
            "d" => DataTypeKind::Domain,
            "r" => DataTypeKind::Range,
            _ => DataTypeKind::Base,
        },
        owner: row.text(4).to_owned(),
        comment: row.string(5),
        labels: array(row.text(6)),
        fields: fields
            .map(|(name, type_name)| Field {
                category: PostgresDialect.type_category(&type_name),
                name,
                type_name,
            })
            .collect(),
        domain: row.get(9).map(|base_type| Domain {
            base_type: base_type.to_owned(),
            nullable: row.bool(10),
            default: row.string(11),
            checks: array(row.text(12))
                .into_iter()
                .zip(array(row.text(13)))
                .collect(),
        }),
    }
}

fn server(rows: &Server) -> ServerObjects {
    let databases = rows.databases.iter().map(|row| Database {
        name: row.text(0).to_owned(),
        owner: row.text(1).to_owned(),
        encoding: row.text(2).to_owned(),
    });
    let extensions = rows.extensions.iter().map(|row| Extension {
        name: row.text(0).to_owned(),
        version: row.text(1).to_owned(),
        schema: row.text(2).to_owned(),
        comment: row.string(3),
    });
    let roles = rows.roles.iter().map(|row| Role {
        name: row.text(0).to_owned(),
        can_login: row.bool(1),
        superuser: row.bool(2),
        create_databases: row.bool(3),
        create_roles: row.bool(4),
        inherits: row.bool(5),
        replication: row.bool(6),
        bypasses_policies: row.bool(7),
        // -1 means no limit and doesn't parse.
        connection_limit: row.parse(8),
        member_of: array(row.text(9)),
    });
    let mut server = ServerObjects {
        databases: databases.collect(),
        extensions: extensions.collect(),
        roles: roles.collect(),
    };
    server.databases.sort_by(|a, b| a.name.cmp(&b.name));
    server.extensions.sort_by(|a, b| a.name.cmp(&b.name));
    server.roles.sort_by(|a, b| a.name.cmp(&b.name));
    server
}

/// Reads a one-dimensional array as Postgres prints it, such as `{a,"b c"}`.
fn array(text: &str) -> Vec<String> {
    let Some(inner) = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')) else {
        return Vec::new();
    };
    if inner.is_empty() {
        return Vec::new();
    }
    let mut items = vec![String::new()];
    let mut quoted = false;
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        let next = match c {
            '"' => {
                quoted = !quoted;
                continue;
            }
            '\\' => chars.next(),
            ',' if !quoted => {
                items.push(String::new());
                continue;
            }
            c => Some(c),
        };
        if let Some(item) = items.last_mut() {
            item.extend(next);
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::array;

    #[test]
    fn reads_arrays() {
        assert_eq!(array("{}"), [""; 0]);
        assert_eq!(array(""), [""; 0]);
        assert_eq!(array("{a,b}"), ["a", "b"]);
        assert_eq!(
            array(r#"{"a,b","say \"hi\"","back\\slash",""}"#),
            ["a,b", "say \"hi\"", "back\\slash", ""]
        );
    }
}
