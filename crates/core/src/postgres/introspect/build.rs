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
            privileges: privileges(row, 5),
            extension: row.string(6),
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

    let mut needs = contents.dependencies.as_ref().map(dependencies);
    let mut needs = |class, id| {
        let found = needs.as_mut().and_then(|needs| needs.remove(&(class, id)));
        found.unwrap_or_default()
    };

    let mut relations = relations(contents);
    for row in contents.relations.iter() {
        let id = row.parse::<u32>(1).unwrap_or_default();
        let mut relation = relations.remove(&id);
        add(row.text(0), &mut |schema| {
            if let Some(mut relation) = relation.take() {
                relation.depends_on = needs('r', id);
                schema.relations.push(relation);
            }
        });
    }
    for row in contents.routines.iter() {
        let mut routine = Some(routine(row));
        add(row.text(0), &mut |schema| {
            if let Some(mut routine) = routine.take() {
                routine.depends_on = needs('f', routine.id);
                schema.routines.push(routine);
            }
        });
    }
    for row in contents.sequences.iter() {
        add(row.text(0), &mut |schema| {
            schema.sequences.push(sequence(row));
        });
    }
    for row in contents.types.iter() {
        add(row.text(0), &mut |schema| {
            let mut data_type = data_type(row);
            data_type.depends_on = needs('t', data_type.id);
            schema.types.push(data_type);
        });
    }
    for row in contents.default_privileges.iter() {
        add(row.text(0), &mut |schema| {
            schema.default_privileges.push(DefaultPrivileges {
                role: row.text(1).to_owned(),
                objects: row.text(2).to_owned(),
                privileges: privileges(row, 3),
            });
        });
    }
    for schema in schemas {
        schema.relations.sort_by(|a, b| a.name.cmp(&b.name));
        schema
            .routines
            .sort_by(|a, b| (&a.name, &a.signature).cmp(&(&b.name, &b.signature)));
        schema.sequences.sort_by(|a, b| a.name.cmp(&b.name));
        schema.types.sort_by(|a, b| a.name.cmp(&b.name));
        schema
            .default_privileges
            .sort_by(|a, b| (&a.role, &a.objects).cmp(&(&b.role, &b.objects)));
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
    each(&contents.parents, &|relation, row| {
        let parent = ObjectName::new(row.text(1), row.text(2));
        relation.inherits.push(parent);
    });
    each(&contents.rules, &|relation, row| {
        relation.rules.push(Rule {
            name: row.text(1).to_owned(),
            mode: firing(row.text(2)),
            definition: row.text(3).trim_end_matches(';').to_owned(),
            comment: row.string(4),
        });
    });
    each(&contents.statistics, &|relation, row| {
        relation.statistics.push(Statistics {
            name: ObjectName::new(row.text(1), row.text(2)),
            definition: row.text(3).to_owned(),
            comment: row.string(4),
        });
    });
    for relation in relations.values_mut() {
        relation.rules.sort_by(|a, b| a.name.cmp(&b.name));
        relation.statistics.sort_by(|a, b| a.name.cmp(&b.name));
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
        kind: relation_kind(row.text(3)),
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
        unlogged: row.bool(13),
        force_row_security: row.bool(14),
        replica_identity: match row.text(15) {
            "n" => ReplicaIdentity::Nothing,
            "f" => ReplicaIdentity::Full,
            "i" => row
                .string(16)
                .map_or(ReplicaIdentity::Default, ReplicaIdentity::Index),
            _ => ReplicaIdentity::Default,
        },
        options: array(row.text(17)),
        tablespace: row.string(18),
        access_method: row.string(19),
        of_type: row.string(20),
        unpopulated: row.bool(21),
        foreign: row.string(22).map(|server| Foreign {
            server,
            options: array(row.text(23)),
        }),
        privileges: privileges(row, 24),
        extension: row.string(25),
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
        inherited: row.bool(13),
        not_null: row.string(14).map(|name| NotNull {
            name,
            no_inherit: row.bool(15),
            not_validated: row.bool(16),
            inherited: row.bool(17),
        }),
        storage: row.string(18),
        compression: row.string(19),
        statistics: row.parse(20),
        options: array(row.text(21)),
        foreign_options: array(row.text(22)),
        privileges: privileges(row, 23),
    }
}

fn constraint(row: Row<'_>) -> Constraint {
    Constraint {
        name: row.text(1).to_owned(),
        unnamed: false,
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
        inherited: row.bool(13),
        comment: row.string(14),
    }
}

fn foreign_key(row: Row<'_>) -> ForeignKey {
    ForeignKey {
        name: row.text(1).to_owned(),
        unnamed: false,
        columns: array(row.text(3)),
        definition: row.text(4).to_owned(),
        deferrable: row.bool(5),
        initially_deferred: row.bool(6),
        validated: row.bool(7),
        references: ObjectName::new(row.text(8), row.text(9)),
        referenced_columns: array(row.text(10)),
        on_update: action(row.text(11)),
        on_delete: action(row.text(12)),
        inherited: row.bool(13),
        comment: row.string(14),
        is_virtual: false,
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
    let filled = |text: &String| Some(text.clone()).filter(|text| !text.is_empty());
    let (collations, classes) = (array(row.text(17)), array(row.text(18)));
    let options: Vec<u8> = row
        .text(19)
        .split_whitespace()
        .filter_map(|bits| bits.parse().ok())
        .collect();
    let keys = array(row.text(16)).into_iter().enumerate();
    let keys = keys.map(|(ix, expression)| {
        let bits = options.get(ix).copied().unwrap_or_default();
        IndexKey {
            expression,
            collation: collations.get(ix).and_then(filled),
            operator_class: classes.get(ix).and_then(filled),
            descending: bits & 1 != 0,
            nulls_first: bits & 2 != 0,
        }
    });
    Index {
        keys: keys.collect(),
        predicate: row.string(20),
        nulls_not_distinct: row.bool(21),
        id: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        method: row.text(3).to_owned(),
        unique: row.bool(4),
        primary: row.bool(5),
        valid: row.bool(6),
        columns,
        included: included.into_iter().flatten().collect(),
        definition: row.text(9).to_owned(),
        constraint: row.bool(10),
        inherited: row.bool(11),
        clustered: row.bool(12),
        options: array(row.text(13)),
        tablespace: row.string(14),
        comment: row.string(15),
    }
}

fn firing(code: &str) -> Firing {
    match code {
        "D" => Firing::Never,
        "R" => Firing::Replica,
        "A" => Firing::Always,
        _ => Firing::Origin,
    }
}

fn trigger(row: Row<'_>) -> Trigger {
    Trigger {
        name: row.text(1).to_owned(),
        enabled: row.bool(2),
        function: ObjectName::new(row.text(3), row.text(4)),
        definition: row.text(5).to_owned(),
        mode: firing(row.text(6)),
        inherited: row.bool(7),
        comment: row.string(8),
        settings: Vec::new(),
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
        comment: row.string(7),
    }
}

fn routine(row: Row<'_>) -> Routine {
    Routine {
        id: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        kind: routine_kind(row.text(3)),
        owner: row.text(4).to_owned(),
        arguments: row.text(5).to_owned(),
        signature: row.text(6).to_owned(),
        returns: row.string(7),
        language: row.text(8).to_owned(),
        comment: row.string(9),
        definition: row.string(10),
        privileges: privileges(row, 11),
        extension: row.string(12),
        settings: Vec::new(),
        depends_on: Vec::new(),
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
        identity: row.bool(15),
        unlogged: row.bool(16),
        privileges: privileges(row, 17),
        extension: row.string(18),
    }
}

fn data_type(row: Row<'_>) -> DataType {
    let filled = |text: String| Some(text).filter(|text| !text.is_empty());
    let fields = array(row.text(7))
        .into_iter()
        .zip(array(row.text(8)))
        .zip(array(row.text(14)))
        .zip(array(row.text(15)));
    DataType {
        id: row.parse(1).unwrap_or_default(),
        name: row.text(2).to_owned(),
        kind: type_kind(row.text(3)),
        owner: row.text(4).to_owned(),
        comment: row.string(5),
        labels: array(row.text(6)),
        fields: fields
            .map(|(((name, type_name), collation), comment)| Field {
                category: PostgresDialect.type_category(&type_name),
                name,
                type_name,
                collation: filled(collation),
                comment: filled(comment),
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
            collation: row.string(16),
        }),
        parts: array(row.text(17)),
        privileges: privileges(row, 18),
        extension: row.string(19),
        depends_on: Vec::new(),
    }
}

fn server(rows: &Server) -> ServerObjects {
    let databases = rows.databases.iter().map(database);
    let extension = |row: Row<'_>| Extension {
        name: row.text(0).to_owned(),
        version: row.text(1).to_owned(),
        schema: row.text(2).to_owned(),
        comment: row.string(3),
    };
    let foreign_servers = rows.foreign_servers.iter().map(|row| ForeignServer {
        name: row.text(0).to_owned(),
        owner: row.text(1).to_owned(),
        wrapper: row.text(2).to_owned(),
        server_type: row.string(3),
        version: row.string(4),
        options: array(row.text(5)),
        comment: row.string(6),
        privileges: privileges(row, 7),
    });
    let current = rows.databases.iter().find(|row| row.bool(12));
    let mut server = ServerObjects {
        databases: databases.collect(),
        extensions: rows.extensions.iter().map(extension).collect(),
        available_extensions: rows.available_extensions.iter().map(extension).collect(),
        roles: rows.roles.iter().map(role).collect(),
        foreign_servers: foreign_servers.collect(),
        publications: rows.publications.iter().map(publication).collect(),
        current_database: current.map_or_else(String::new, |row| row.text(0).to_owned()),
    };
    server.databases.sort_by(|a, b| a.name.cmp(&b.name));
    server.extensions.sort_by(|a, b| a.name.cmp(&b.name));
    let available = &mut server.available_extensions;
    available.sort_by(|a, b| a.name.cmp(&b.name));
    server.roles.sort_by(|a, b| a.name.cmp(&b.name));
    server.foreign_servers.sort_by(|a, b| a.name.cmp(&b.name));
    server.publications.sort_by(|a, b| a.name.cmp(&b.name));
    server
}

fn database(row: Row<'_>) -> Database {
    let mut locale = Vec::new();
    let mut add = |name: &str, value: &str| locale.push((name.to_owned(), value.to_owned()));
    match row.text(6) {
        "i" => add("LOCALE_PROVIDER", "icu"),
        "b" => add("LOCALE_PROVIDER", "builtin"),
        _ => {}
    }
    add("LC_COLLATE", row.text(4));
    add("LC_CTYPE", row.text(5));
    match (row.text(6), row.get(7)) {
        ("i", Some(name)) => add("ICU_LOCALE", name),
        ("b", Some(name)) => add("BUILTIN_LOCALE", name),
        _ => {}
    }
    Database {
        name: row.text(0).to_owned(),
        owner: row.text(1).to_owned(),
        encoding: row.text(2).to_owned(),
        comment: row.string(3),
        locale,
        tablespace: row.string(8),
        // -1 means no limit and doesn't parse.
        connection_limit: row.parse(9),
        settings: array(row.text(10)),
        privileges: privileges(row, 11),
    }
}

fn role(row: Row<'_>) -> Role {
    let memberships: Vec<_> = array(row.text(9))
        .iter()
        .filter_map(|text| {
            let mut parts = text.splitn(4, ',');
            let mut flag = || match parts.next() {
                Some("true") => Some(true),
                Some("false") => Some(false),
                _ => None,
            };
            let (admin, inherit, set) = (flag()?, flag(), flag());
            Some(Membership {
                role: parts.next()?.to_owned(),
                admin,
                inherit,
                set,
            })
        })
        .collect();
    Role {
        name: row.text(0).to_owned(),
        // The server keeps this prefix for itself.
        system: row.text(0).starts_with("pg_"),
        can_login: row.bool(1),
        superuser: row.bool(2),
        create_databases: row.bool(3),
        create_roles: row.bool(4),
        inherits: row.bool(5),
        replication: row.bool(6),
        bypasses_policies: row.bool(7),
        connection_limit: row.parse(8),
        member_of: memberships.iter().map(|m| m.role.clone()).collect(),
        memberships,
        valid_until: row.string(10),
        settings: array(row.text(11)),
        comment: row.string(12),
        privileges: Privileges::default(),
    }
}

fn publication(row: Row<'_>) -> Publication {
    let operations = ["insert", "update", "delete", "truncate"]
        .into_iter()
        .zip(4..)
        .filter(|(_, column)| row.bool(*column));
    Publication {
        name: row.text(0).to_owned(),
        owner: row.text(1).to_owned(),
        all_tables: row.bool(2),
        contents: array(row.text(3)),
        operations: operations.map(|(name, _)| name.to_owned()).collect(),
        via_root: row.bool(8),
        comment: row.string(9),
    }
}

/// Reads what [`queries`](super::queries) says about an access list.
fn privileges(row: Row<'_>, column: usize) -> Privileges {
    let mut privileges = Privileges::default();
    for text in array(row.text(column)) {
        let mut chars = text.chars();
        let (Some(sign), Some(star)) = (chars.next(), chars.next()) else {
            continue;
        };
        let Some((privilege, role)) = chars.as_str().split_once(':') else {
            continue;
        };
        let grant = Grant {
            role: Some(role.to_owned()).filter(|role| !role.is_empty()),
            privilege: privilege.to_owned(),
            grantable: star == '*',
        };
        match sign {
            '+' => privileges.granted.push(grant),
            _ => privileges.revoked.push(grant),
        }
    }
    privileges.granted.sort();
    privileges.revoked.sort();
    privileges
}

/// What each object needs, by its class and number.
fn dependencies(rows: &crate::Rows) -> HashMap<(char, u32), Vec<ObjectRef>> {
    let mut needs = HashMap::<_, Vec<ObjectRef>>::new();
    for row in rows.iter() {
        let class = row.text(0).chars().next().unwrap_or_default();
        let source = (class, row.parse(1).unwrap_or_default());
        let kind = match (row.text(2), row.text(3)) {
            ("r", "S") => ObjectKind::Sequence,
            ("r", code) => ObjectKind::Relation(relation_kind(code)),
            ("f", code) => ObjectKind::Routine(routine_kind(code)),
            (_, code) => ObjectKind::Type(type_kind(code)),
        };
        let mut object = ObjectRef::new(kind, ObjectName::new(row.text(4), row.text(5)));
        object.detail = row.string(6);
        needs.entry(source).or_default().push(object);
    }
    for list in needs.values_mut() {
        list.sort_by(|a, b| (&a.name, &a.detail).cmp(&(&b.name, &b.detail)));
    }
    needs
}

pub(in crate::postgres) fn relation_kind(code: &str) -> RelationKind {
    match code {
        "p" => RelationKind::PartitionedTable,
        "v" => RelationKind::View,
        "m" => RelationKind::MaterializedView,
        "f" => RelationKind::ForeignTable,
        _ => RelationKind::Table,
    }
}

pub(in crate::postgres) fn routine_kind(code: &str) -> RoutineKind {
    match code {
        "p" => RoutineKind::Procedure,
        "a" => RoutineKind::Aggregate,
        "w" => RoutineKind::Window,
        _ => RoutineKind::Function,
    }
}

pub(in crate::postgres) fn type_kind(code: &str) -> DataTypeKind {
    match code {
        "e" => DataTypeKind::Enum,
        "c" => DataTypeKind::Composite,
        "d" => DataTypeKind::Domain,
        "r" => DataTypeKind::Range,
        _ => DataTypeKind::Base,
    }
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
