//! Everything the catalog knows about an object, as lines of a few tables.

use gpui_kit::SharedString;
use otterbase_core::catalog::*;

use crate::ui::{bytes, grouped};

/// All lines have the same height, so thousands of them are no problem.
#[derive(Debug, PartialEq)]
pub enum Line {
    Space,
    Title(&'static str),
    /// The names of the columns below, each with its share of the width.
    Head(&'static [(&'static str, f32)]),
    Cells(&'static [(&'static str, f32)], Vec<Cell>),
}

#[derive(Debug, Default, PartialEq)]
pub struct Cell {
    pub text: SharedString,
    /// Another object that a click leads to.
    pub link: Option<ObjectRef>,
}

type Columns = &'static [(&'static str, f32)];

const PROPERTIES: Columns = &[("Property", 1.), ("Value", 4.)];

#[derive(Default)]
struct Lines(Vec<Line>);

fn cell(text: impl Into<String>) -> Cell {
    Cell {
        text: text.into().into(),
        link: None,
    }
}

fn optional(text: &Option<String>) -> Cell {
    cell(text.clone().unwrap_or_default())
}

fn yes(is: bool) -> Cell {
    cell(if is { "Yes" } else { "" })
}

fn link(kind: ObjectKind, name: &ObjectName) -> Cell {
    Cell {
        text: name.to_string().into(),
        link: Some(ObjectRef::new(kind, name.clone())),
    }
}

impl Lines {
    /// Rows without a value are left out.
    fn properties(&mut self, rows: Vec<(&str, Cell)>) {
        let rows = rows.into_iter().filter(|(_, value)| !value.text.is_empty());
        let rows = rows.map(|(name, value)| vec![cell(name), value]);
        self.0
            .extend(rows.map(|cells| Line::Cells(PROPERTIES, cells)));
    }

    fn table(&mut self, title: &'static str, columns: Columns, rows: Vec<Vec<Cell>>) {
        if !rows.is_empty() {
            self.0.push(Line::Space);
            self.0.push(Line::Title(title));
            self.0.push(Line::Head(columns));
            let rows = rows.into_iter().map(|cells| Line::Cells(columns, cells));
            self.0.extend(rows);
        }
    }

    fn privileges(&mut self, privileges: &Privileges) {
        const COLUMNS: Columns = &[("Role", 1.), ("Privilege", 1.), ("May grant it", 3.)];
        let everyone = |role: &Option<String>| cell(role.as_deref().unwrap_or("Everyone"));
        let granted = privileges.granted.iter().map(|grant| {
            vec![
                everyone(&grant.role),
                cell(grant.privilege.clone()),
                yes(grant.grantable),
            ]
        });
        self.table("Granted privileges", COLUMNS, granted.collect());
        const REVOKED: Columns = &[("Role", 1.), ("Privilege", 4.)];
        let revoked = privileges
            .revoked
            .iter()
            .map(|grant| vec![everyone(&grant.role), cell(grant.privilege.clone())]);
        self.table("Revoked privileges", REVOKED, revoked.collect());
    }
}

/// `None` if the object isn't there any longer.
pub fn lines(
    catalog: &Catalog,
    object: &ObjectRef,
    size: Option<&RelationSize>,
) -> Option<Vec<Line>> {
    let mut lines = Lines::default();
    let name = &object.name.name;
    if object.kind.is_in_schema() || object.kind == ObjectKind::Schema {
        let schema = catalog.schema(&object.name.schema)?;
        match object.kind {
            ObjectKind::Schema => self::schema(&mut lines, schema),
            ObjectKind::Routine(_) => {
                let signature = object.detail.as_deref().unwrap_or_default();
                routine(&mut lines, schema.routine(object.kind, name, signature)?);
            }
            ObjectKind::Sequence => sequence(&mut lines, schema.sequence(name)?),
            ObjectKind::Event => event(&mut lines, schema.event(name)?),
            ObjectKind::Type(_) => data_type(&mut lines, schema.data_type(name)?),
            _ => relation(&mut lines, catalog, schema, schema.relation(name)?, size),
        }
        return Some(lines.0);
    }
    let server = catalog.server.as_ref()?;
    match object.kind {
        ObjectKind::Extension => {
            let extension = server.extensions.iter().find(|e| e.name == *name)?;
            lines.properties(vec![
                ("Version", cell(&extension.version)),
                ("Schema", cell(&extension.schema)),
                ("Comment", optional(&extension.comment)),
            ]);
        }
        ObjectKind::Role => role(&mut lines, server.roles.iter().find(|r| r.name == *name)?),
        ObjectKind::Database => {
            let database = server.databases.iter().find(|d| d.name == *name)?;
            let mut rows = vec![
                ("Owner", cell(&database.owner)),
                ("Encoding", cell(&database.encoding)),
            ];
            let locale = database.locale.iter();
            rows.extend(locale.map(|(name, value)| (name.as_str(), cell(value))));
            rows.extend([
                ("Tablespace", optional(&database.tablespace)),
                ("Most connections", number(database.connection_limit)),
                ("Settings", cell(database.settings.join(", "))),
                ("Comment", optional(&database.comment)),
            ]);
            lines.properties(rows);
            lines.privileges(&database.privileges);
        }
        ObjectKind::ForeignServer => {
            let server = server.foreign_servers.iter().find(|s| s.name == *name)?;
            lines.properties(vec![
                ("Owner", cell(&server.owner)),
                ("Wrapper", cell(&server.wrapper)),
                ("Type", optional(&server.server_type)),
                ("Version", optional(&server.version)),
                ("Options", cell(server.options.join(", "))),
                ("Comment", optional(&server.comment)),
            ]);
            lines.privileges(&server.privileges);
        }
        ObjectKind::Publication => {
            let publication = server.publications.iter().find(|p| p.name == *name)?;
            lines.properties(vec![
                ("Owner", cell(&publication.owner)),
                ("Publishes", cell(publication.operations.join(", "))),
                ("All tables", yes(publication.all_tables)),
                ("Comment", optional(&publication.comment)),
            ]);
            let contents = publication.contents.iter();
            let contents = contents.map(|item| vec![cell(item)]);
            lines.table("Contents", &[("Definition", 1.)], contents.collect());
        }
        _ => return None,
    }
    Some(lines.0)
}

fn number(value: Option<u32>) -> Cell {
    cell(value.map(|value| value.to_string()).unwrap_or_default())
}

fn schema(lines: &mut Lines, schema: &Schema) {
    let count = |number: usize| cell(grouped(number));
    lines.properties(vec![
        ("Owner", cell(&schema.owner)),
        ("Comment", optional(&schema.comment)),
        ("Collation", optional(&schema.collation)),
        ("Tables and views", count(schema.relations.len())),
        ("Functions and procedures", count(schema.routines.len())),
        ("Sequences", count(schema.sequences.len())),
        ("Types", count(schema.types.len())),
        (
            "Events",
            match schema.events.len() {
                // Only some databases have them at all.
                0 => Cell::default(),
                number => count(number),
            },
        ),
    ]);
    lines.privileges(&schema.privileges);
}

fn routine(lines: &mut Lines, routine: &Routine) {
    lines.properties(vec![
        ("Kind", cell(ObjectKind::Routine(routine.kind).label())),
        ("Arguments", cell(&routine.arguments)),
        ("Returns", optional(&routine.returns)),
        ("Language", cell(&routine.language)),
        ("Owner", cell(&routine.owner)),
        ("From extension", optional(&routine.extension)),
        ("Settings", cell(routine.settings.join(", "))),
        ("Comment", optional(&routine.comment)),
    ]);
    lines.privileges(&routine.privileges);
}

fn sequence(lines: &mut Lines, sequence: &Sequence) {
    let owner = sequence.owned_by.as_ref();
    lines.properties(vec![
        ("Type", cell(&sequence.type_name)),
        ("Starts with", cell(sequence.start.to_string())),
        ("Increment", cell(sequence.increment.to_string())),
        ("Smallest value", cell(sequence.min.to_string())),
        ("Largest value", cell(sequence.max.to_string())),
        ("Cached values", cell(sequence.cache.to_string())),
        ("Starts over at the end", yes(sequence.cycles)),
        (
            "Belongs to",
            cell(owner.map_or(String::new(), |(table, column)| format!("{table}.{column}"))),
        ),
        ("Owner", cell(&sequence.owner)),
        ("Comment", optional(&sequence.comment)),
    ]);
    lines.privileges(&sequence.privileges);
}

fn event(lines: &mut Lines, event: &Event) {
    lines.properties(vec![
        ("Runs", cell(event.schedule.to_lowercase())),
        ("Enabled", yes(event.enabled)),
        ("Owner", cell(&event.owner)),
        ("Settings", cell(event.settings.join(", "))),
        ("Comment", optional(&event.comment)),
    ]);
}

fn data_type(lines: &mut Lines, data_type: &DataType) {
    let mut rows = vec![
        ("Kind", cell(ObjectKind::Type(data_type.kind).label())),
        ("Owner", cell(&data_type.owner)),
        ("From extension", optional(&data_type.extension)),
        ("Comment", optional(&data_type.comment)),
    ];
    if let Some(domain) = &data_type.domain {
        rows.extend([
            ("Based on", cell(&domain.base_type)),
            ("Default", optional(&domain.default)),
            ("Not null", yes(!domain.nullable)),
            ("Collation", optional(&domain.collation)),
        ]);
    }
    rows.extend(data_type.parts.iter().filter_map(|part| {
        let (name, value) = part.split_once(" = ")?;
        Some((name, cell(value)))
    }));
    lines.properties(rows);
    let labels = data_type.labels.iter().map(|label| vec![cell(label)]);
    lines.table("Values", &[("Value", 1.)], labels.collect());
    let fields = data_type.fields.iter().map(|field| {
        vec![
            cell(&field.name),
            cell(&field.type_name),
            optional(&field.comment),
        ]
    });
    const FIELDS: Columns = &[("Name", 1.), ("Type", 1.), ("Comment", 2.)];
    lines.table("Fields", FIELDS, fields.collect());
    let checks = data_type.domain.iter().flat_map(|domain| &domain.checks);
    let checks = checks.map(|(name, definition)| vec![cell(name), cell(definition)]);
    const CHECKS: Columns = &[("Name", 1.), ("Definition", 3.)];
    lines.table("Checks", CHECKS, checks.collect());
    lines.privileges(&data_type.privileges);
}

fn role(lines: &mut Lines, role: &Role) {
    lines.properties(vec![
        ("Can log in", yes(role.can_login)),
        ("Superuser", yes(role.superuser)),
        ("Creates databases", yes(role.create_databases)),
        ("Creates roles", yes(role.create_roles)),
        ("Uses the rights of its groups", yes(role.inherits)),
        ("Replication", yes(role.replication)),
        ("Ignores row security", yes(role.bypasses_policies)),
        ("Most connections", number(role.connection_limit)),
        ("Password valid until", optional(&role.valid_until)),
        ("Settings", cell(role.settings.join(", "))),
        ("Comment", optional(&role.comment)),
    ]);
    let groups = role.memberships.iter().map(|membership| {
        let mut group = cell(&membership.role);
        group.link = Some(ObjectRef::server(ObjectKind::Role, &membership.role));
        vec![group, yes(membership.admin)]
    });
    const GROUPS: Columns = &[("Role", 1.), ("May add others", 4.)];
    lines.table("Member of", GROUPS, groups.collect());
    lines.privileges(&role.privileges);
}

fn relation(
    lines: &mut Lines,
    catalog: &Catalog,
    schema: &Schema,
    relation: &Relation,
    size: Option<&RelationSize>,
) {
    let table = ObjectKind::Relation(RelationKind::Table);
    let bytes_of =
        |get: fn(&RelationSize) -> u64| cell(size.map_or(String::new(), |s| bytes(get(s))));
    let partition = relation.partition_of.as_ref();
    let mut rows = vec![
        ("Kind", cell(ObjectKind::Relation(relation.kind).label())),
        ("Owner", cell(&relation.owner)),
        ("Comment", optional(&relation.comment)),
        (
            "Rows",
            cell(relation.estimated_rows.map_or(String::new(), |rows| {
                format!("about {}", grouped(rows as usize))
            })),
        ),
        ("Size", bytes_of(RelationSize::total)),
        ("Rows take up", bytes_of(|size| size.table)),
        (
            "Long values take up",
            cell(
                size.and_then(|size| size.toast)
                    .map_or(String::new(), bytes),
            ),
        ),
        ("Indexes take up", bytes_of(|size| size.indexes)),
        ("Partitioned by", optional(&relation.partition_key)),
        (
            "Partition of",
            partition.map_or(Cell::default(), |partition| link(table, &partition.parent)),
        ),
        (
            "Holds",
            cell(partition.map_or("", |partition| &partition.bound)),
        ),
        ("Tablespace", optional(&relation.tablespace)),
        ("Access method", optional(&relation.access_method)),
        ("Options", cell(relation.options.join(", "))),
        ("Unlogged", yes(relation.unlogged)),
        ("Row security", yes(relation.row_security)),
        ("From extension", optional(&relation.extension)),
    ];
    if let Some(foreign) = &relation.foreign {
        rows.push(("Server", cell(&foreign.server)));
        rows.push(("Server options", cell(foreign.options.join(", "))));
    }
    rows.extend(
        relation
            .inherits
            .iter()
            .map(|name| ("Inherits", link(table, name))),
    );
    lines.properties(rows);

    const COLUMNS: Columns = &[
        ("Name", 2.),
        ("Type", 2.),
        ("Not null", 0.8),
        ("Default", 2.),
        ("Comment", 3.),
    ];
    let columns = relation.columns.iter().map(|column| {
        vec![
            cell(&column.name),
            cell(&column.type_name),
            yes(!column.nullable),
            cell(default(column)),
            optional(&column.comment),
        ]
    });
    lines.table("Columns", COLUMNS, columns.collect());

    const CONSTRAINTS: Columns = &[("Name", 2.), ("Definition", 5.), ("Comment", 2.8)];
    let constraints = relation.constraints.iter().map(|constraint| {
        vec![
            cell(&constraint.name),
            cell(&constraint.definition),
            optional(&constraint.comment),
        ]
    });
    lines.table("Keys and checks", CONSTRAINTS, constraints.collect());

    const KEYS: Columns = &[
        ("Name", 2.),
        ("Columns", 2.),
        ("References", 2.8),
        ("On update", 1.),
        ("On delete", 1.),
        ("Comment", 1.),
    ];
    let keys = relation.foreign_keys.iter().map(|key| {
        let kind = catalog
            .relation(&key.references)
            .map_or(table, |target| ObjectKind::Relation(target.kind));
        let mut target = link(kind, &key.references);
        target.text = format!("{} ({})", key.references, key.referenced_columns.join(", ")).into();
        vec![
            cell(&key.name),
            cell(key.columns.join(", ")),
            target,
            cell(action(key.on_update)),
            cell(action(key.on_delete)),
            optional(&key.comment),
        ]
    });
    lines.table("Foreign keys", KEYS, keys.collect());

    const INDEXES: Columns = &[
        ("Name", 2.),
        ("Columns", 2.),
        ("Method", 1.),
        ("Unique", 0.8),
        ("Size", 1.),
        ("Comment", 3.),
    ];
    let indexes = relation.indexes.iter().map(|index| {
        let columns = index.columns.iter();
        let columns: Vec<_> = columns
            .map(|column| column.as_deref().unwrap_or("expression"))
            .collect();
        let sizes = size.into_iter().flat_map(|size| &size.index_sizes);
        let size = sizes.clone().find(|size| size.name == index.name);
        vec![
            cell(&index.name),
            cell(columns.join(", ")),
            cell(&index.method),
            yes(index.unique),
            cell(size.map_or(String::new(), |size| bytes(size.bytes))),
            optional(&index.comment),
        ]
    });
    lines.table("Indexes", INDEXES, indexes.collect());

    const TRIGGERS: Columns = &[
        ("Name", 2.),
        ("Function", 2.),
        ("State", 1.),
        ("Comment", 4.8),
    ];
    let triggers = relation.triggers.iter().map(|trigger| {
        let state = match trigger.mode {
            Firing::Origin => "On",
            Firing::Never => "Off",
            Firing::Replica => "On replicas",
            Firing::Always => "Always",
        };
        vec![
            cell(&trigger.name),
            cell(trigger.function.to_string()),
            cell(state),
            optional(&trigger.comment),
        ]
    });
    lines.table("Triggers", TRIGGERS, triggers.collect());

    const POLICIES: Columns = &[
        ("Name", 2.),
        ("For", 1.),
        ("Roles", 1.),
        ("Visible rows", 3.),
        ("Allowed rows", 2.8),
    ];
    let policies = relation.policies.iter().map(|policy| {
        vec![
            cell(&policy.name),
            cell(&policy.command),
            cell(policy.roles.join(", ")),
            optional(&policy.using),
            optional(&policy.check),
        ]
    });
    lines.table("Policies", POLICIES, policies.collect());

    const RULES: Columns = &[("Name", 2.), ("Definition", 7.8)];
    let rules = relation.rules.iter();
    let rules = rules.map(|rule| vec![cell(&rule.name), cell(&rule.definition)]);
    lines.table("Rules", RULES, rules.collect());

    const PARTITIONS: Columns = &[("Name", 2.), ("Holds", 5.), ("Rows", 2.8)];
    let partitions = schema.partitions(relation).map(|partition| {
        let name = ObjectName::new(schema.name.clone(), partition.name.clone());
        let of = partition.partition_of.as_ref();
        vec![
            link(ObjectKind::Relation(partition.kind), &name),
            cell(of.map_or("", |of| &of.bound)),
            cell(partition.estimated_rows.map_or(String::new(), |rows| {
                format!("about {}", grouped(rows as usize))
            })),
        ]
    });
    lines.table("Partitions", PARTITIONS, partitions.collect());
    lines.privileges(&relation.privileges);
}

fn default(column: &Column) -> String {
    match &column.generated {
        Generated::No => column.default.clone().unwrap_or_default(),
        Generated::IdentityAlways => "Identity, always".into(),
        Generated::IdentityByDefault => "Identity, unless given".into(),
        Generated::Stored(expression) | Generated::Virtual(expression) => {
            format!("Computed: {expression}")
        }
    }
}

fn action(action: ForeignKeyAction) -> &'static str {
    match action {
        ForeignKeyAction::NoAction => "",
        ForeignKeyAction::Restrict => "Restrict",
        ForeignKeyAction::Cascade => "Cascade",
        ForeignKeyAction::SetNull => "Set null",
        ForeignKeyAction::SetDefault => "Set default",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_shows_only_what_it_has() {
        let table = Relation {
            name: "orders".into(),
            owner: "ann".into(),
            columns: vec![Column {
                name: "id".into(),
                type_name: "integer".into(),
                default: Some("1".into()),
                ..Column::default()
            }],
            foreign_keys: vec![ForeignKey {
                name: "customer".into(),
                columns: vec!["id".into()],
                references: ObjectName::new("shop", "customers"),
                referenced_columns: vec!["id".into()],
                ..ForeignKey::default()
            }],
            ..Relation::default()
        };
        let schema = Schema {
            name: "shop".into(),
            relations: vec![table],
            ..Schema::default()
        };
        let catalog = Catalog {
            schemas: vec![schema.into()],
            server: None,
        };
        let name = ObjectName::new("shop", "orders");
        let object = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), name.clone());
        let found = lines(&catalog, &object, None).unwrap();
        let titles: Vec<_> = found
            .iter()
            .filter_map(|line| match line {
                Line::Title(title) => Some(*title),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["Columns", "Foreign keys"]);
        let links = found.iter().filter_map(|line| match line {
            Line::Cells(_, cells) => cells.iter().find_map(|cell| cell.link.clone()),
            _ => None,
        });
        let links: Vec<_> = links.map(|link| link.name.to_string()).collect();
        assert_eq!(links, ["shop.customers"]);
        for line in &found {
            if let Line::Cells(columns, cells) = line {
                assert_eq!(columns.len(), cells.len());
            }
        }
        let gone = ObjectRef::new(ObjectKind::Sequence, name);
        assert!(lines(&catalog, &gone, None).is_none());
    }
}
