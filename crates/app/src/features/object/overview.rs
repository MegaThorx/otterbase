//! Everything the catalog knows about an object, as lines of a few tables.

use gpui_kit::SharedString;
use otterbase_core::{catalog::*, data::Reference as Incoming};

use crate::ui::{bytes, grouped};

/// Everything about an object, for each page of its tab. A page without lines
/// has nothing to show.
#[derive(Debug, Default, PartialEq)]
pub struct Pages {
    pub overview: Vec<Line>,
    pub keys: Vec<Line>,
    pub privileges: Vec<Line>,
}

/// Lines are drawn as they come into view, so thousands are no problem.
#[derive(Debug, PartialEq)]
pub enum Line {
    Title(&'static str),
    /// The names of the columns below, each with its share of the width.
    Head(&'static [(&'static str, f32)]),
    Cells(&'static [(&'static str, f32)], Vec<Cell>),
    /// What matters most, with its value.
    Facts(Vec<(&'static str, SharedString)>),
    /// Two titles next to each other.
    Titles(Option<&'static str>, Option<&'static str>),
    /// A relation from here, and one to here.
    References(Box<(Option<Reference>, Option<Reference>)>),
}

#[derive(Debug, PartialEq)]
pub struct Reference {
    pub title: SharedString,
    pub text: SharedString,
    /// The table at the other end.
    pub link: ObjectRef,
}

/// How a cell is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    #[default]
    Plain,
    Quiet,
    /// As it stands in SQL.
    Code,
    /// A check mark instead of the text.
    Check,
    /// A key instead of the text.
    Key,
}

#[derive(Debug, Default, PartialEq)]
pub struct Cell {
    pub text: SharedString,
    pub look: Look,
    /// Another object that a click leads to.
    pub link: Option<ObjectRef>,
}

type Columns = &'static [(&'static str, f32)];

const PROPERTIES: Columns = &[("Property", 1.), ("Value", 4.)];

#[derive(Default)]
struct Lines {
    pages: Pages,
}

fn cell(text: impl Into<String>) -> Cell {
    Cell {
        text: text.into().into(),
        ..Cell::default()
    }
}

fn code(text: impl Into<String>) -> Cell {
    Cell {
        look: Look::Code,
        ..cell(text)
    }
}

fn optional(text: &Option<String>) -> Cell {
    cell(text.clone().unwrap_or_default())
}

fn yes(is: bool) -> Cell {
    Cell {
        look: Look::Check,
        ..cell(if is { "Yes" } else { "" })
    }
}

fn link(kind: ObjectKind, name: &ObjectName) -> Cell {
    Cell {
        text: name.to_string().into(),
        link: Some(ObjectRef::new(kind, name.clone())),
        ..Cell::default()
    }
}

fn table(lines: &mut Vec<Line>, title: &'static str, columns: Columns, rows: Vec<Vec<Cell>>) {
    if !rows.is_empty() {
        lines.push(Line::Title(title));
        lines.push(Line::Head(columns));
        let rows = rows.into_iter().map(|cells| Line::Cells(columns, cells));
        lines.extend(rows);
    }
}

impl Lines {
    /// Rows without a value are left out.
    fn properties(&mut self, rows: Vec<(&str, Cell)>) {
        let rows = rows.into_iter().filter(|(_, value)| !value.text.is_empty());
        let rows = rows.map(|(name, value)| {
            let name = Cell {
                look: Look::Quiet,
                ..cell(name)
            };
            Line::Cells(PROPERTIES, vec![name, value])
        });
        self.pages.overview.extend(rows);
    }

    fn table(&mut self, title: &'static str, columns: Columns, rows: Vec<Vec<Cell>>) {
        table(&mut self.pages.overview, title, columns, rows);
    }

    fn keys(&mut self, title: &'static str, columns: Columns, rows: Vec<Vec<Cell>>) {
        table(&mut self.pages.keys, title, columns, rows);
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
        let lines = &mut self.pages.privileges;
        table(lines, "Granted privileges", COLUMNS, granted.collect());
        const REVOKED: Columns = &[("Role", 1.), ("Privilege", 4.)];
        let revoked = privileges
            .revoked
            .iter()
            .map(|grant| vec![everyone(&grant.role), cell(grant.privilege.clone())]);
        table(lines, "Revoked privileges", REVOKED, revoked.collect());
    }
}

/// `incoming` are the foreign keys of other tables. `None` if the object isn't there any longer.
pub fn lines(
    catalog: &Catalog,
    object: &ObjectRef,
    size: Option<&RelationSize>,
    incoming: &[Incoming],
) -> Option<Pages> {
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
            _ => relation(
                &mut lines,
                catalog,
                schema,
                schema.relation(name)?,
                size,
                incoming,
            ),
        }
        return Some(lines.pages);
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
    Some(lines.pages)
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
    incoming: &[Incoming],
) {
    let table = ObjectKind::Relation(RelationKind::Table);
    let bytes_of = |get: fn(&RelationSize) -> u64| size.map(|size| bytes(get(size)));
    let rows = relation.estimated_rows.map(|rows| grouped(rows as usize));
    let facts = [
        ("Rows, about", rows),
        ("Rows take up", bytes_of(|size| size.table)),
        ("Indexes take up", bytes_of(|size| size.indexes)),
        ("Owner", Some(relation.owner.clone())),
    ];
    let facts = facts.into_iter().filter_map(|(name, value)| {
        let value = value.filter(|value| !value.is_empty())?;
        Some((name, value.into()))
    });
    let facts: Vec<_> = facts.collect();
    if !facts.is_empty() {
        lines.pages.overview.push(Line::Facts(facts));
    }
    columns(lines, relation);
    references(lines, catalog, relation, incoming);
    keys(lines, catalog, relation, size);
    others(lines, schema, relation);

    let partition = relation.partition_of.as_ref();
    let mut rows = vec![
        ("Kind", cell(ObjectKind::Relation(relation.kind).label())),
        ("Comment", optional(&relation.comment)),
        (
            "Takes up in all",
            cell(bytes_of(RelationSize::total).unwrap_or_default()),
        ),
        (
            "Long values take up",
            cell(
                size.and_then(|size| size.toast)
                    .map_or(String::new(), bytes),
            ),
        ),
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
    lines.pages.overview.push(Line::Title("Details"));
    lines.properties(rows);
    lines.privileges(&relation.privileges);
}

fn columns(lines: &mut Lines, relation: &Relation) {
    let mut key = relation.constraints.iter();
    let key = key.find(|constraint| constraint.kind == ConstraintKind::PrimaryKey);
    let is_key = |name: &String| key.is_some_and(|key| key.columns.contains(name));
    const COLUMNS: Columns = &[
        ("", 0.3),
        ("Column", 2.),
        ("Type", 2.),
        ("Not null", 0.8),
        ("Default", 2.2),
        ("Comment", 2.4),
    ];
    let columns = relation.columns.iter().map(|column| {
        vec![
            Cell {
                look: Look::Key,
                ..cell(match is_key(&column.name) {
                    true => "Primary key",
                    false => "",
                })
            },
            cell(&column.name),
            code(&column.type_name),
            yes(!column.nullable),
            code(default(column)),
            optional(&column.comment),
        ]
    });
    lines.table("Columns", COLUMNS, columns.collect());
}

/// Where rows lead to, and what leads here.
fn references(lines: &mut Lines, catalog: &Catalog, relation: &Relation, incoming: &[Incoming]) {
    let table = ObjectKind::Relation(RelationKind::Table);
    let mut from = relation.foreign_keys.iter().map(|key| {
        let kind = catalog
            .relation(&key.references)
            .map_or(table, |target| ObjectKind::Relation(target.kind));
        let text = match key.on_delete {
            ForeignKeyAction::NoAction | ForeignKeyAction::Restrict => {
                "A row there can't be deleted while rows here point to it"
            }
            ForeignKeyAction::Cascade => "Deleting a row there deletes the rows here as well",
            ForeignKeyAction::SetNull => "Deleting a row there leaves this empty",
            ForeignKeyAction::SetDefault => "Deleting a row there sets this to its default",
        };
        Reference {
            title: format!(
                "{} to {} ({})",
                key.columns.join(", "),
                key.references,
                key.referenced_columns.join(", ")
            )
            .into(),
            text: text.into(),
            link: ObjectRef::new(kind, key.references.clone()),
        }
    });
    let mut to = incoming.iter().map(|incoming| {
        let columns = incoming.key.columns.join(", ");
        let text = match incoming.key.on_delete {
            ForeignKeyAction::NoAction | ForeignKeyAction::Restrict => {
                "its rows keep the ones here from being deleted"
            }
            ForeignKeyAction::Cascade => "its rows are deleted together with the ones here",
            ForeignKeyAction::SetNull => "emptied when the row here is deleted",
            ForeignKeyAction::SetDefault => "set to its default when the row here is deleted",
        };
        Reference {
            title: incoming.table.to_string().into(),
            text: format!("By {columns}, {text}").into(),
            link: ObjectRef::new(table, incoming.table.clone()),
        }
    });
    let titles = (
        (from.len() > 0).then_some("Points to"),
        (to.len() > 0).then_some("Is pointed to by"),
    );
    let count = from.len().max(to.len());
    if count > 0 {
        lines.pages.overview.push(Line::Titles(titles.0, titles.1));
        let pairs = (0..count).map(|_| Line::References(Box::new((from.next(), to.next()))));
        lines.pages.overview.extend(pairs);
    }
}

fn keys(lines: &mut Lines, catalog: &Catalog, relation: &Relation, size: Option<&RelationSize>) {
    let table = ObjectKind::Relation(RelationKind::Table);
    const CONSTRAINTS: Columns = &[("Name", 2.), ("Definition", 5.), ("Comment", 2.8)];
    let constraints = relation.constraints.iter().map(|constraint| {
        vec![
            cell(&constraint.name),
            code(&constraint.definition),
            optional(&constraint.comment),
        ]
    });
    lines.keys("Keys and checks", CONSTRAINTS, constraints.collect());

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
    lines.keys("Foreign keys", KEYS, keys.collect());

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
    lines.keys("Indexes", INDEXES, indexes.collect());
}

fn others(lines: &mut Lines, schema: &Schema, relation: &Relation) {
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
            code(policy.using.clone().unwrap_or_default()),
            code(policy.check.clone().unwrap_or_default()),
        ]
    });
    lines.table("Policies", POLICIES, policies.collect());

    const RULES: Columns = &[("Name", 2.), ("Definition", 7.8)];
    let rules = relation.rules.iter();
    let rules = rules.map(|rule| vec![cell(&rule.name), code(&rule.definition)]);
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

    fn titles(lines: &[Line]) -> Vec<&'static str> {
        let titles = lines.iter().flat_map(|line| match line {
            Line::Title(title) => vec![*title],
            Line::Titles(one, other) => one.iter().chain(other).copied().collect(),
            _ => Vec::new(),
        });
        titles.collect()
    }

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
        let incoming = Incoming {
            table: ObjectName::new("shop", "payments"),
            key: ForeignKey {
                columns: vec!["order_id".into()],
                on_delete: ForeignKeyAction::Cascade,
                ..ForeignKey::default()
            },
        };
        let pages = lines(&catalog, &object, None, &[incoming]).unwrap();
        assert_eq!(
            titles(&pages.overview),
            ["Columns", "Points to", "Is pointed to by", "Details"]
        );
        assert_eq!(titles(&pages.keys), ["Foreign keys"]);
        assert!(pages.privileges.is_empty());
        let facts = Line::Facts(vec![("Owner", "ann".into())]);
        assert_eq!(pages.overview[0], facts);
        let mut references = pages.overview.iter().filter_map(|line| match line {
            Line::References(both) => Some((both.0.as_ref()?, both.1.as_ref()?)),
            _ => None,
        });
        let (from, to) = references.next().unwrap();
        assert_eq!(from.title, "id to shop.customers (id)");
        assert_eq!(from.link.name.to_string(), "shop.customers");
        assert_eq!(to.title, "shop.payments");
        assert!(to.text.starts_with("By order_id, its rows are deleted"));
        let found: Vec<_> = pages.overview.iter().chain(&pages.keys).collect();
        let links = found.iter().filter_map(|line| match line {
            Line::Cells(_, cells) => cells.iter().find_map(|cell| cell.link.clone()),
            _ => None,
        });
        let links: Vec<_> = links.map(|link| link.name.to_string()).collect();
        assert_eq!(links, ["shop.customers"]);
        for line in found {
            if let Line::Cells(columns, cells) = line {
                assert_eq!(columns.len(), cells.len());
            }
        }
        let gone = ObjectRef::new(ObjectKind::Sequence, name);
        assert!(lines(&catalog, &gone, None, &[]).is_none());
    }
}
