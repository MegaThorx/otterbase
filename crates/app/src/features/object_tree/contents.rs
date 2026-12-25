//! The rows inside of a schema, a table, and a server.

use gpui_kit::{SharedString, assets::IconName};
use otterbase_core::catalog::{
    Column, ConstraintKind, DataType, DataTypeKind, ObjectKind, ObjectName, ObjectRef, Relation,
    RelationKind, Routine, RoutineKind, Schema, ServerObjects,
};

use super::rows::{Builder, Row, child_id};

/// The group an object is in, and whether that group is open at first.
pub fn group_of(kind: ObjectKind) -> Option<(&'static str, bool)> {
    Some(match kind {
        ObjectKind::Relation(RelationKind::Table | RelationKind::PartitionedTable) => {
            ("Tables", true)
        }
        ObjectKind::Relation(RelationKind::View) => ("Views", false),
        ObjectKind::Relation(RelationKind::MaterializedView) => ("Materialized views", false),
        ObjectKind::Relation(RelationKind::ForeignTable) => ("Foreign tables", false),
        ObjectKind::Routine(RoutineKind::Function | RoutineKind::Window) => ("Functions", false),
        ObjectKind::Routine(RoutineKind::Procedure) => ("Procedures", false),
        ObjectKind::Routine(RoutineKind::Aggregate) => ("Aggregates", false),
        ObjectKind::Sequence => ("Sequences", false),
        ObjectKind::Event => ("Events", false),
        ObjectKind::Type(_) => ("Types", false),
        ObjectKind::Column => ("Columns", true),
        ObjectKind::Constraint => ("Keys and checks", false),
        ObjectKind::ForeignKey => ("Foreign keys", false),
        ObjectKind::Index => ("Indexes", false),
        ObjectKind::Trigger => ("Triggers", false),
        ObjectKind::Policy => ("Policies", false),
        ObjectKind::Rule => ("Rules", false),
        ObjectKind::Extension => ("Extensions", false),
        ObjectKind::Role => ("Roles", false),
        ObjectKind::Database => ("Databases", false),
        ObjectKind::ForeignServer => ("Foreign servers", false),
        ObjectKind::Publication => ("Publications", false),
        ObjectKind::Schema => return None,
    })
}

pub fn icon_of(kind: ObjectKind) -> IconName {
    match kind {
        ObjectKind::Schema => IconName::Layers,
        ObjectKind::Relation(RelationKind::Table) => IconName::Table2,
        ObjectKind::Relation(RelationKind::PartitionedTable) => IconName::TableProperties,
        ObjectKind::Relation(RelationKind::View) => IconName::Eye,
        ObjectKind::Relation(RelationKind::MaterializedView) => IconName::ScanEye,
        ObjectKind::Relation(RelationKind::ForeignTable) => IconName::Globe,
        ObjectKind::Column => IconName::Columns2,
        ObjectKind::Constraint => IconName::KeyRound,
        ObjectKind::ForeignKey => IconName::Link,
        ObjectKind::Index => IconName::ListTree,
        ObjectKind::Trigger => IconName::Zap,
        ObjectKind::Policy => IconName::Shield,
        ObjectKind::Rule => IconName::Workflow,
        ObjectKind::Routine(RoutineKind::Aggregate) => IconName::Sigma,
        ObjectKind::Routine(_) => IconName::SquareFunction,
        ObjectKind::Sequence => IconName::ListOrdered,
        ObjectKind::Event => IconName::CalendarClock,
        ObjectKind::Type(_) => IconName::Shapes,
        ObjectKind::Extension => IconName::Puzzle,
        ObjectKind::Role => IconName::UserRound,
        ObjectKind::Database => IconName::Database,
        ObjectKind::ForeignServer => IconName::Server,
        ObjectKind::Publication => IconName::Rss,
    }
}

pub fn first_line(text: Option<&str>) -> SharedString {
    let line = text.and_then(|text| text.lines().next());
    line.map(|line| line.trim().to_owned())
        .unwrap_or_default()
        .into()
}

/// `integer · Who buys`, without the dot if either is missing.
fn with_comment(text: impl AsRef<str>, comment: Option<&str>) -> SharedString {
    let (text, comment) = (text.as_ref(), first_line(comment));
    match (text.is_empty(), comment.is_empty()) {
        (_, true) => text.to_owned().into(),
        (true, false) => comment,
        (false, false) => format!("{text} · {comment}").into(),
    }
}

/// An object of a schema, before it becomes a row.
struct Item<'a> {
    kind: ObjectKind,
    name: &'a str,
    detail: SharedString,
    /// The arguments of a routine.
    signature: Option<&'a str>,
    muted: bool,
    relation: Option<&'a Relation>,
}

pub fn schema(builder: &mut Builder, schema: &Schema, parent: u64, depth: usize) {
    let (system, filtering) = (builder.view.system, builder.view.is_filtering());
    let is_shown = |extension: &Option<String>| system || extension.is_none();
    // A partition stands under its table, if that is in the same schema.
    let is_top = |relation: &&Relation| {
        filtering
            || relation
                .partition_of
                .as_ref()
                .is_none_or(|partition| partition.parent.schema != schema.name)
    };
    let relations = |kinds: &'static [RelationKind]| -> Vec<&Relation> {
        let relations = schema.relations.iter();
        relations
            .filter(|relation| kinds.contains(&relation.kind) && is_shown(&relation.extension))
            .filter(is_top)
            .collect()
    };
    let routines = |kinds: &'static [RoutineKind]| -> Vec<&Routine> {
        let routines = schema.routines.iter();
        routines
            .filter(|routine| kinds.contains(&routine.kind) && is_shown(&routine.extension))
            .collect()
    };
    for kinds in [
        &[RelationKind::Table, RelationKind::PartitionedTable][..],
        &[RelationKind::View],
        &[RelationKind::MaterializedView],
        &[RelationKind::ForeignTable],
    ] {
        let relations = relations(kinds);
        // So that there is a place to make the first one.
        if relations.is_empty() && kinds[0] == RelationKind::Table && !filtering && !schema.system {
            builder.empty_group(parent, depth, "Tables", &schema.name);
        }
        group(builder, schema, parent, depth, &relations, |relation| {
            Item {
                kind: ObjectKind::Relation(relation.kind),
                name: &relation.name,
                detail: first_line(relation.comment.as_deref()),
                signature: None,
                muted: relation.extension.is_some(),
                relation: Some(relation),
            }
        });
    }
    for kinds in [
        &[RoutineKind::Function, RoutineKind::Window][..],
        &[RoutineKind::Procedure],
        &[RoutineKind::Aggregate],
    ] {
        let routines = routines(kinds);
        group(builder, schema, parent, depth, &routines, |routine| Item {
            kind: ObjectKind::Routine(routine.kind),
            name: &routine.name,
            detail: with_comment(
                format!("({})", routine.signature),
                routine.comment.as_deref(),
            ),
            signature: Some(&routine.signature),
            muted: routine.extension.is_some(),
            relation: None,
        });
    }
    // Those of identity columns belong to the column.
    let sequences = schema.sequences.iter();
    let sequences: Vec<_> = sequences
        .filter(|sequence| !sequence.identity && is_shown(&sequence.extension))
        .collect();
    group(builder, schema, parent, depth, &sequences, |sequence| {
        Item {
            kind: ObjectKind::Sequence,
            name: &sequence.name,
            detail: with_comment(&sequence.type_name, sequence.comment.as_deref()),
            signature: None,
            muted: sequence.extension.is_some(),
            relation: None,
        }
    });
    let events: Vec<_> = schema.events.iter().collect();
    group(builder, schema, parent, depth, &events, |event| Item {
        kind: ObjectKind::Event,
        name: &event.name,
        detail: with_comment(event.schedule.to_lowercase(), event.comment.as_deref()),
        signature: None,
        muted: !event.enabled,
        relation: None,
    });
    let types = schema.types.iter();
    let types: Vec<_> = types.filter(|t| is_shown(&t.extension)).collect();
    group(builder, schema, parent, depth, &types, |data_type| Item {
        kind: ObjectKind::Type(data_type.kind),
        name: &data_type.name,
        detail: with_comment(type_detail(data_type), data_type.comment.as_deref()),
        signature: None,
        muted: data_type.extension.is_some(),
        relation: None,
    });
}

fn type_detail(data_type: &DataType) -> String {
    match (data_type.kind, &data_type.domain) {
        (DataTypeKind::Domain, Some(domain)) => domain.base_type.clone(),
        (kind, _) => ObjectKind::Type(kind).label().to_owned(),
    }
}

/// The objects of one kind. They are all of the same kind, so the first says
/// which group it is.
fn group<'a, T>(
    builder: &mut Builder,
    schema: &Schema,
    parent: u64,
    depth: usize,
    objects: &[&'a T],
    item: impl Fn(&'a T) -> Item<'a>,
) {
    let Some(first) = objects.first() else {
        return;
    };
    let Some((title, open)) = group_of(item(first).kind) else {
        return;
    };
    let start = builder.built.rows.len();
    let (id, expanded) = builder.group(parent, depth, title, &schema.name, objects.len(), open);
    if !expanded {
        return;
    }
    let mut shown = 0;
    for object in objects {
        let item = item(object);
        let found = builder.view.matches(item.name);
        if builder.view.is_filtering() && found.is_none() {
            continue;
        }
        shown += 1;
        let name = ObjectName::new(schema.name.clone(), item.name);
        let mut object = ObjectRef::new(item.kind, name);
        object.detail = item.signature.map(str::to_owned);
        let row_id = object_id(id, item.name, item.signature);
        let expanded = item
            .relation
            .map(|_| builder.view.is_expanded(row_id, false));
        builder.push(Row {
            detail: item.detail,
            node: builder.object(object),
            icon: Some(icon_of(item.kind)),
            expanded,
            muted: item.muted,
            found,
            ..Row::new(row_id, depth + 1, item.name.to_owned())
        });
        if let (Some(relation), Some(true)) = (item.relation, expanded) {
            parts(builder, schema, relation, row_id, depth + 2);
        }
    }
    if builder.view.is_filtering() {
        match shown {
            0 => builder.built.rows.truncate(start),
            _ => builder.built.rows[start].detail = crate::ui::grouped(shown).into(),
        }
    }
}

/// Routines can share a name, so their arguments count as well.
pub fn object_id(group: u64, name: &str, signature: Option<&str>) -> u64 {
    match signature {
        Some(signature) => child_id(child_id(group, "object", name), "arguments", signature),
        None => child_id(group, "object", name),
    }
}

/// What belongs to a table.
fn parts(builder: &mut Builder, schema: &Schema, relation: &Relation, parent: u64, depth: usize) {
    let name = ObjectName::new(schema.name.clone(), relation.name.clone());
    let mut list = |kind: ObjectKind, parts: Vec<(&str, SharedString, IconName)>| {
        let Some((title, open)) = group_of(kind) else {
            return;
        };
        // The filter is about objects, so their parts are shown as usual.
        let id = child_id(parent, "group", title);
        if parts.is_empty() {
            return;
        }
        let expanded = builder.view.is_expanded(id, open);
        builder.push(Row {
            detail: crate::ui::grouped(parts.len()).into(),
            group: builder.group_node(title, name.clone()),
            expanded: Some(expanded),
            ..Row::new(id, depth, title)
        });
        for (part, detail, icon) in parts.into_iter().filter(|_| expanded) {
            let object = ObjectRef::new(kind, name.clone()).with_detail(part);
            builder.push(Row {
                detail,
                node: builder.object(object),
                icon: Some(icon),
                ..Row::new(object_id(id, part, None), depth + 1, part.to_owned())
            });
        }
    };
    let columns = relation.columns.iter();
    let columns = columns.map(|column| {
        (
            column.name.as_str(),
            with_comment(column_detail(column), column.comment.as_deref()),
            column_icon(relation, column),
        )
    });
    list(ObjectKind::Column, columns.collect());
    let constraints = relation.constraints.iter().map(|constraint| {
        let icon = match constraint.kind {
            ConstraintKind::PrimaryKey => IconName::KeyRound,
            ConstraintKind::Unique => IconName::FingerprintPattern,
            ConstraintKind::Check => IconName::CircleCheck,
            ConstraintKind::Exclusion => IconName::CircleSlash,
        };
        let detail = with_comment(&constraint.definition, constraint.comment.as_deref());
        (constraint.name.as_str(), detail, icon)
    });
    list(ObjectKind::Constraint, constraints.collect());
    let keys = relation.foreign_keys.iter().map(|key| {
        let detail = format!(
            "{} → {} ({})",
            key.columns.join(", "),
            key.references,
            key.referenced_columns.join(", ")
        );
        let detail = with_comment(detail, key.comment.as_deref());
        (key.name.as_str(), detail, icon_of(ObjectKind::ForeignKey))
    });
    list(ObjectKind::ForeignKey, keys.collect());
    let indexes = relation.indexes.iter().map(|index| {
        let columns = index.columns.iter();
        let columns: Vec<_> = columns
            .map(|name| name.as_deref().unwrap_or("expression"))
            .collect();
        let unique = if index.unique { " unique" } else { "" };
        let detail = format!("{}{unique} ({})", index.method, columns.join(", "));
        let detail = with_comment(detail, index.comment.as_deref());
        (index.name.as_str(), detail, icon_of(ObjectKind::Index))
    });
    list(ObjectKind::Index, indexes.collect());
    let triggers = relation.triggers.iter().map(|trigger| {
        let detail = first_line(trigger.comment.as_deref());
        (trigger.name.as_str(), detail, icon_of(ObjectKind::Trigger))
    });
    list(ObjectKind::Trigger, triggers.collect());
    let policies = relation.policies.iter().map(|policy| {
        let detail = format!(
            "{} for {}",
            policy.command.to_lowercase(),
            policy.roles.join(", ")
        );
        let detail = with_comment(detail, policy.comment.as_deref());
        (policy.name.as_str(), detail, icon_of(ObjectKind::Policy))
    });
    list(ObjectKind::Policy, policies.collect());
    let rules = relation.rules.iter().map(|rule| {
        let detail = first_line(rule.comment.as_deref());
        (rule.name.as_str(), detail, icon_of(ObjectKind::Rule))
    });
    list(ObjectKind::Rule, rules.collect());

    if relation.kind == RelationKind::PartitionedTable {
        partitions(builder, schema, relation, parent, depth);
    }
}

fn partitions(
    builder: &mut Builder,
    schema: &Schema,
    relation: &Relation,
    parent: u64,
    depth: usize,
) {
    let partitions: Vec<_> = schema.partitions(relation).collect();
    if partitions.is_empty() {
        return;
    }
    let id = child_id(parent, "group", "Partitions");
    let expanded = builder.view.is_expanded(id, false);
    let of = ObjectName::new(schema.name.clone(), relation.name.clone());
    builder.push(Row {
        group: builder.group_node("Partitions", of),
        detail: crate::ui::grouped(partitions.len()).into(),
        expanded: Some(expanded),
        ..Row::new(id, depth, "Partitions")
    });
    for partition in partitions.into_iter().filter(|_| expanded) {
        let kind = ObjectKind::Relation(partition.kind);
        let row_id = object_id(id, &partition.name, None);
        let expanded = builder.view.is_expanded(row_id, false);
        let bound = partition.partition_of.as_ref().map(|of| of.bound.as_str());
        let name = ObjectName::new(schema.name.clone(), partition.name.clone());
        builder.push(Row {
            detail: with_comment(bound.unwrap_or_default(), partition.comment.as_deref()),
            node: builder.object(ObjectRef::new(kind, name)),
            icon: Some(icon_of(kind)),
            expanded: Some(expanded),
            ..Row::new(row_id, depth + 1, partition.name.clone())
        });
        if expanded {
            parts(builder, schema, partition, row_id, depth + 2);
        }
    }
}

fn column_detail(column: &Column) -> String {
    let null = if column.nullable { "" } else { " not null" };
    format!("{}{null}", column.type_name)
}

fn column_icon(relation: &Relation, column: &Column) -> IconName {
    let is_in = |columns: &[String]| columns.contains(&column.name);
    let mut constraints = relation.constraints.iter();
    if constraints.any(|c| c.kind == ConstraintKind::PrimaryKey && is_in(&c.columns)) {
        IconName::KeyRound
    } else if relation.foreign_keys.iter().any(|key| is_in(&key.columns)) {
        IconName::Link
    } else {
        icon_of(ObjectKind::Column)
    }
}

/// Everything outside of schemas except for the databases.
pub fn server(builder: &mut Builder, server: &ServerObjects, parent: u64) {
    let system = builder.view.system;
    let mut list = |kind: ObjectKind, items: Vec<(&str, SharedString)>| {
        let Some((title, open)) = group_of(kind) else {
            return;
        };
        let (id, expanded) = builder.group(parent, 1, title, "", items.len(), open);
        for (name, detail) in items.into_iter().filter(|_| expanded) {
            builder.push(Row {
                detail,
                node: builder.object(ObjectRef::server(kind, name)),
                icon: Some(icon_of(kind)),
                ..Row::new(object_id(id, name, None), 2, name.to_owned())
            });
        }
    };
    let extensions = server.extensions.iter().map(|extension| {
        let detail = with_comment(&extension.version, extension.comment.as_deref());
        (extension.name.as_str(), detail)
    });
    list(ObjectKind::Extension, extensions.collect());
    let servers = server.foreign_servers.iter().map(|server| {
        let detail = with_comment(&server.wrapper, server.comment.as_deref());
        (server.name.as_str(), detail)
    });
    list(ObjectKind::ForeignServer, servers.collect());
    let publications = server.publications.iter().map(|publication| {
        let comment = first_line(publication.comment.as_deref());
        (publication.name.as_str(), comment)
    });
    list(ObjectKind::Publication, publications.collect());
    let roles = server.roles.iter().filter(|role| system || !role.system);
    let roles = roles.map(|role| {
        let word = match (role.superuser, role.can_login) {
            (true, _) => "superuser",
            (_, true) => "can log in",
            _ => "group",
        };
        (
            role.name.as_str(),
            with_comment(word, role.comment.as_deref()),
        )
    });
    list(ObjectKind::Role, roles.collect());
}
