//! DDL for PostgreSQL 12 and later.
//!
//! The server writes the definitions of views, routines, indexes, constraints,
//! and triggers itself, and the catalog keeps them. The rest is put together
//! here. The goal is that running a script in an empty database gives the same
//! catalog again; `tests/ddl.rs` checks that.

mod action;
mod alter;
mod names;
mod objects;
mod parts;
mod relation;
mod server;

use std::collections::{HashMap, HashSet};

use super::PostgresDialect;
use crate::{
    Dialect as _,
    catalog::*,
    ddl::{
        Action, Change, DdlWriter, Features, Options, Part, Plan, PlanStep, Renames, RoutineHeader,
        Script, Step, TextHeader, Warning, order,
    },
    dialect::{TokenKind, tokens},
};

pub struct PostgresDdl;

const FEATURES: Features = Features {
    databases: true,
    owners: true,
    exact_names: true,
    cascade: true,
    materialized_views: true,
    trigger_functions: true,
    rules: true,
    policies: true,
    events: false,
    types: true,
    extensions: true,
    partition_tables: true,
    deferrable: true,
    exclusions: true,
    idle_checks: false,
    unique_constraints: true,
    partial_indexes: true,
    concurrent_indexes: true,
    idle_indexes: false,
    identity: true,
    column_order: false,
    hidden_columns: false,
    nullable_keys: false,
    schemas: true,
    empties_by_delete: false,
    routines: true,
    included_columns: true,
    deferrable_foreign_keys: true,
    unnamed_constraints: false,
    key_type: "bigint",
    untyped_columns: false,
    table_options: &[],
    view_columns: true,
    overloads: true,
    shared_key_names: false,
    engines: &[],
    sequences: &["smallint", "integer", "bigint"],
    largest_number: i64::MAX,
    defaults: &[
        "now()",
        "CURRENT_DATE",
        "gen_random_uuid()",
        "true",
        "false",
        "0",
        "''",
    ],
    collations: &[
        "\"C\"",
        "\"POSIX\"",
        "\"und-x-icu\"",
        "\"en-x-icu\"",
        "\"de-x-icu\"",
    ],
};

impl DdlWriter for PostgresDdl {
    fn create(&self, catalog: &Catalog, object: &ObjectRef, options: Options) -> Option<Script> {
        let mut writer = Writer::new(catalog, options);
        let schema = catalog.schema(&object.name.schema).map(|schema| &**schema);
        match object.kind {
            ObjectKind::Schema => writer.schemas(&[schema?]),
            ObjectKind::Relation(_) => {
                let relation = schema?.relation(&object.name.name)?;
                writer.single_relation(schema?, relation);
            }
            ObjectKind::Routine(_) => {
                let signature = object.detail.as_deref().unwrap_or_default();
                writer.routine(
                    schema?,
                    schema?.routine(object.kind, &object.name.name, signature)?,
                );
            }
            ObjectKind::Sequence => {
                let sequence = schema?.sequence(&object.name.name)?;
                writer.sequence(schema?, sequence);
                writer.sequence_owner(schema?, sequence);
            }
            ObjectKind::Type(_) => {
                writer.data_type(schema?, schema?.data_type(&object.name.name)?);
            }
            kind if kind.is_part() => {
                let relation = schema?.relation(&object.name.name)?;
                writer.part(schema?, relation, object)?;
            }
            _ => writer.server_object(catalog.server.as_deref()?, object)?,
        }
        Some(writer.finish())
    }

    fn create_all(&self, catalog: &Catalog, options: Options) -> Script {
        let mut writer = Writer::new(catalog, options);
        let schemas: Vec<&Schema> = catalog
            .schemas
            .iter()
            .map(|schema| &**schema)
            .filter(|schema| !schema.system && schema.extension.is_none())
            .collect();
        writer.schemas(&schemas);
        writer.finish()
    }

    fn drop(&self, object: &ObjectRef) -> String {
        drop(object)
    }

    fn type_names(&self) -> &'static [&'static str] {
        &[
            "integer",
            "bigint",
            "text",
            "boolean",
            "numeric",
            "timestamptz",
            "date",
            "uuid",
            "jsonb",
            "varchar",
            "smallint",
            "real",
            "double precision",
            "timestamp",
            "time",
            "timetz",
            "interval",
            "char",
            "bytea",
            "json",
            "text[]",
            "integer[]",
            "bigint[]",
            "uuid[]",
            "serial",
            "bigserial",
            "inet",
            "cidr",
            "macaddr",
            "money",
            "xml",
            "bit",
            "varbit",
            "tsvector",
            "tsquery",
            "point",
            "line",
            "lseg",
            "box",
            "path",
            "polygon",
            "circle",
            "int4range",
            "int8range",
            "numrange",
            "tsrange",
            "tstzrange",
            "daterange",
            "name",
            "oid",
        ]
    }

    fn index_methods(&self) -> &'static [&'static str] {
        &["btree", "hash", "gin", "gist", "brin", "spgist"]
    }

    fn name(&self, name: &ObjectName) -> String {
        qualified(name)
    }

    fn read_name(&self, sql: &str) -> Option<ObjectName> {
        parts::read_name(sql)
    }

    fn plain_name(&self, expression: &str) -> Option<String> {
        parts::plain_name(expression)
    }

    fn index_keys(&self, sql: &str) -> Vec<IndexKey> {
        parts::index_keys(sql)
    }

    fn index_key(&self, key: &IndexKey) -> String {
        parts::index_key(key, true)
    }

    fn act(&self, action: &Action<'_>) -> Vec<PlanStep> {
        action::act(action)
    }

    fn text_header(&self, sql: &str) -> Option<TextHeader> {
        parts::text_header(sql)
    }

    fn column(&self, column: &Column) -> String {
        relation::column(column, None)
    }

    fn alter(&self, change: Change<'_>) -> Option<Plan> {
        Some(alter::alter(change))
    }

    fn rename(&self, catalog: &Catalog, renames: &Renames) -> Catalog {
        alter::rename(catalog, renames)
    }

    fn lock(&self, object: &ObjectRef) -> Option<String> {
        let is_table = matches!(
            object.kind,
            ObjectKind::Relation(RelationKind::Table | RelationKind::PartitionedTable)
        );
        // Reading and changing rows goes on until the first real change.
        let mode = "SHARE UPDATE EXCLUSIVE MODE";
        is_table.then(|| format!("LOCK TABLE {} IN {mode}", qualified(&object.name)))
    }

    fn features(&self) -> Features {
        FEATURES
    }

    fn can_alter(&self) -> bool {
        true
    }

    fn usual_names(&self) -> Option<&'static str> {
        Some("RESET search_path; RESET jit; RESET lock_timeout")
    }

    fn define(&self, part: Part<'_>) -> String {
        match part {
            Part::ForeignKey(key) => parts::foreign_key(key),
            Part::Constraint(constraint) => parts::constraint(constraint),
            Part::Index(table, index) => parts::index(table, index),
            Part::Policy(table, policy) => relation::policy(policy, &qualified(table)),
        }
    }

    fn canonical_type(&self, name: &str) -> String {
        parts::canonical_type(name)
    }

    fn routine_header(&self, sql: &str) -> Option<RoutineHeader> {
        parts::routine_header(sql)
    }
}

/// When a statement runs. Within a stage, statements stay in the order in
/// which they were written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// What has to be final before the rest can start.
    First,
    /// What has to go before anything else can change. Everything still has
    /// its old name.
    Drop,
    RenameSchemas,
    /// Schemas, extensions, and foreign servers.
    Before,
    Rename,
    /// Also changes to what exists.
    Create,
    /// What had to wait for all objects to exist.
    Complete,
    /// Primary keys and the like that aren't part of `CREATE TABLE`.
    Keys,
    Indexes,
    /// What refers to an index.
    AfterIndexes,
    ForeignKeys,
    /// Triggers, rules, and policies.
    Reactions,
    Comments,
    /// Default privileges, which would otherwise change the objects here.
    Last,
    /// What was needed until now.
    Cleanup,
    /// Whatever can't be in a transaction and can wait until the end.
    Concurrent,
}

/// An object inside of a schema.
#[derive(Clone, Copy)]
enum Node<'a> {
    Type(&'a Schema, &'a DataType),
    Sequence(&'a Schema, &'a Sequence),
    Routine(&'a Schema, &'a Routine),
    Relation(&'a Schema, &'a Relation),
}

fn drop(object: &ObjectRef) -> String {
    let name = qualified(&object.name);
    let part = || id(object.detail.as_deref().unwrap_or_default());
    match object.kind {
        ObjectKind::Schema => format!("DROP SCHEMA {}", id(&object.name.schema)),
        ObjectKind::Relation(kind) => format!("DROP {} {name}", relation_word(kind)),
        ObjectKind::Column => format!("ALTER TABLE {name} DROP COLUMN {}", part()),
        ObjectKind::Constraint | ObjectKind::ForeignKey => {
            format!("ALTER TABLE {name} DROP CONSTRAINT {}", part())
        }
        ObjectKind::Index => {
            let index = object.detail.clone().unwrap_or_default();
            let index = ObjectName::new(object.name.schema.clone(), index);
            format!("DROP INDEX {}", qualified(&index))
        }
        ObjectKind::Trigger => format!("DROP TRIGGER {} ON {name}", part()),
        ObjectKind::Policy => format!("DROP POLICY {} ON {name}", part()),
        ObjectKind::Rule => format!("DROP RULE {} ON {name}", part()),
        ObjectKind::Routine(kind) => format!(
            "DROP {} {name}({})",
            routine_word(kind),
            object.detail.as_deref().unwrap_or_default()
        ),
        ObjectKind::Sequence => format!("DROP SEQUENCE {name}"),
        ObjectKind::Event => format!("DROP EVENT {name}"),
        ObjectKind::Type(DataTypeKind::Domain) => format!("DROP DOMAIN {name}"),
        ObjectKind::Type(_) => format!("DROP TYPE {name}"),
        ObjectKind::Extension => format!("DROP EXTENSION {}", id(&object.name.name)),
        ObjectKind::Role => format!("DROP ROLE {}", id(&object.name.name)),
        ObjectKind::Database => format!("DROP DATABASE {}", id(&object.name.name)),
        ObjectKind::ForeignServer => format!("DROP SERVER {}", id(&object.name.name)),
        ObjectKind::Publication => format!("DROP PUBLICATION {}", id(&object.name.name)),
    }
}

struct Writer<'a> {
    catalog: &'a Catalog,
    options: Options,
    steps: Vec<(Stage, PlanStep)>,
    /// The object that is being written.
    object: ObjectRef,
    /// Keys go into `CREATE TABLE`, and foreign keys as well, because the
    /// script is about one table.
    single: bool,
    /// Partitioned tables whose keys and indexes must be written one by one,
    /// from the partitions up, because their names wouldn't come out right.
    by_hand: HashSet<ObjectName>,
    /// Tables whose defaults and checks need something that needs the table.
    deferred: HashSet<ObjectName>,
    /// Tables whose foreign keys can be part of `CREATE TABLE`.
    inline_keys: HashSet<ObjectName>,
    /// Statements to create objects with instead of writing them.
    texts: HashMap<ObjectRef, String>,
}

impl<'a> Writer<'a> {
    fn new(catalog: &'a Catalog, options: Options) -> Self {
        Self {
            catalog,
            options,
            steps: Vec::new(),
            object: ObjectRef::schema(""),
            single: false,
            by_hand: HashSet::new(),
            deferred: HashSet::new(),
            inline_keys: HashSet::new(),
            texts: HashMap::new(),
        }
    }

    fn finish(self) -> Script {
        self.plan().script()
    }

    fn plan(mut self) -> Plan {
        // The sort keeps the order within a stage.
        self.steps.sort_by_key(|(stage, _)| *stage);
        Plan {
            steps: self.steps.into_iter().map(|(_, step)| step).collect(),
            delimiter: None,
        }
    }

    fn write(&mut self, stage: Stage, sql: impl Into<String>) {
        self.write_with(stage, sql, Vec::new());
    }

    fn write_with(&mut self, stage: Stage, sql: impl Into<String>, warnings: Vec<Warning>) {
        let step = Step {
            object: self.object.clone(),
            sql: sql.into(),
        };
        let step = PlanStep {
            step,
            warnings,
            ..PlanStep::new(ObjectRef::schema(""), "")
        };
        self.steps.push((stage, step));
    }

    /// The statement that creates the current object.
    fn create_object(&mut self, stage: Stage, sql: String) {
        let sql = self.texts.get(&self.object).cloned().unwrap_or(sql);
        self.write(stage, sql);
    }

    /// `target` is what stands after `ON`, such as `TABLE shop.orders`.
    fn comment(&mut self, stage: Stage, target: &str, comment: Option<&str>) {
        if let (true, Some(comment)) = (self.options.comments, comment) {
            let text = PostgresDialect.quote_literal(comment);
            self.write(stage, format!("COMMENT ON {target} IS {text}"));
        }
    }

    fn owner(&mut self, stage: Stage, target: &str, owner: &str) {
        if self.options.owners && !owner.is_empty() {
            self.write(stage, format!("ALTER {target} OWNER TO {}", id(owner)));
        }
    }

    fn privileges(&mut self, stage: Stage, target: &str, privileges: &Privileges) {
        self.column_privileges(stage, target, "", privileges);
    }

    /// `columns` is empty or such as ` (id)`.
    fn column_privileges(
        &mut self,
        stage: Stage,
        target: &str,
        columns: &str,
        privileges: &Privileges,
    ) {
        if !self.options.privileges {
            return;
        }
        for (verb, word, grants) in [
            ("REVOKE", "FROM", &privileges.revoked),
            ("GRANT", "TO", &privileges.granted),
        ] {
            let mut groups: Vec<(&Grant, Vec<String>)> = Vec::new();
            for grant in grants {
                let name = format!("{}{columns}", grant.privilege);
                let group = groups.iter_mut().find(|(first, _)| {
                    (&first.role, first.grantable) == (&grant.role, grant.grantable)
                });
                match group {
                    Some((_, names)) => names.push(name),
                    None => groups.push((grant, vec![name])),
                }
            }
            for (grant, names) in groups {
                let names = names.join(", ");
                let role = grant.role.as_deref().map_or("PUBLIC".to_owned(), id);
                let option = match verb == "GRANT" && grant.grantable {
                    true => " WITH GRANT OPTION",
                    false => "",
                };
                self.write(
                    stage,
                    format!("{verb} {names} ON {target} {word} {role}{option}"),
                );
            }
        }
    }

    /// Everything in these schemas.
    fn schemas(&mut self, schemas: &[&'a Schema]) {
        for schema in schemas {
            self.schema(schema);
        }
        if let Some(server) = &self.catalog.server {
            for extension in &server.extensions {
                let schema = self.catalog.schema(&extension.schema);
                if schema.is_none_or(|schema| !schema.system) {
                    self.extension(extension);
                }
            }
            for foreign in &server.foreign_servers {
                self.foreign_server(foreign);
            }
            for publication in &server.publications {
                self.publication(publication);
            }
        }
        self.contents(schemas);
    }

    fn contents(&mut self, schemas: &[&'a Schema]) {
        let (nodes, deferred) = sorted(schemas);
        self.deferred = deferred;
        let mut relations = Vec::new();
        for node in nodes {
            self.node(node);
            if let Node::Relation(schema, relation) = node {
                relations.push((schema, relation));
            }
        }
        self.all_indexes(relations);
    }

    /// Creates an object, without its indexes.
    fn node(&mut self, node: Node<'a>) {
        match node {
            Node::Type(schema, t) => self.data_type(schema, t),
            Node::Sequence(schema, s) => {
                self.sequence(schema, s);
                self.sequence_owner(schema, s);
            }
            Node::Routine(schema, r) => self.routine(schema, r),
            Node::Relation(schema, relation) => self.relation(schema, relation),
        }
    }

    /// The indexes of partitions have to be there when those of the whole
    /// table are made, which then takes them over.
    fn all_indexes(&mut self, mut relations: Vec<(&'a Schema, &'a Relation)>) {
        let depth = |relation: &Relation| {
            let parent = |relation: &Relation| {
                let partition = relation.partition_of.as_ref()?;
                self.catalog.relation(&partition.parent)
            };
            std::iter::successors(parent(relation), |relation| parent(relation)).count()
        };
        relations.sort_by_cached_key(|(_, relation)| std::cmp::Reverse(depth(relation)));
        for (schema, relation) in relations {
            self.indexes(schema, relation);
        }
    }
}

/// The contents of schemas, each after what it needs, and the tables whose
/// defaults and checks have to come later than that.
fn sorted<'a>(schemas: &[&'a Schema]) -> (Vec<Node<'a>>, HashSet<ObjectName>) {
    let mut nodes = Vec::new();
    for schema in schemas {
        let own = |extension: &Option<String>| extension.is_none();
        let types = schema.types.iter().filter(|t| own(&t.extension));
        nodes.extend(types.map(|t| Node::Type(schema, t)));
        let sequences = schema.sequences.iter();
        let sequences = sequences.filter(|s| own(&s.extension) && !s.identity);
        nodes.extend(sequences.map(|s| Node::Sequence(schema, s)));
        let routines = schema.routines.iter().filter(|r| own(&r.extension));
        nodes.extend(routines.map(|r| Node::Routine(schema, r)));
        let relations = schema.relations.iter().filter(|r| own(&r.extension));
        nodes.extend(relations.map(|r| Node::Relation(schema, r)));
    }
    // Kinds are left out of the keys, since names are unique without them.
    let key = |node: &Node<'a>| match *node {
        Node::Type(schema, t) => ('t', &schema.name, &t.name, ""),
        Node::Sequence(schema, s) => ('r', &schema.name, &s.name, ""),
        Node::Routine(schema, r) => ('f', &schema.name, &r.name, r.signature.as_str()),
        Node::Relation(schema, r) => ('r', &schema.name, &r.name, ""),
    };
    let places: HashMap<_, _> = nodes
        .iter()
        .enumerate()
        .map(|(ix, n)| (key(n), ix))
        .collect();
    let place = |object: &'a ObjectRef| {
        let class = match object.kind {
            ObjectKind::Type(_) => 't',
            ObjectKind::Routine(_) => 'f',
            _ => 'r',
        };
        let detail = object.detail.as_deref().unwrap_or_default();
        places
            .get(&(class, &object.name.schema, &object.name.name, detail))
            .copied()
    };
    let needs: Vec<Vec<usize>> = nodes
        .iter()
        .map(|node| match *node {
            Node::Type(_, t) => t.depends_on.iter().filter_map(place).collect(),
            Node::Sequence(..) => Vec::new(),
            Node::Routine(_, r) => r.depends_on.iter().filter_map(place).collect(),
            Node::Relation(_, r) => {
                let parents = r.inherits.iter();
                let parents = parents.chain(r.partition_of.iter().map(|p| &p.parent));
                let parents = parents
                    .filter_map(|name| places.get(&('r', &name.schema, &name.name, "")))
                    .copied();
                let others = r.depends_on.iter().filter_map(place);
                parents.chain(others).collect()
            }
        })
        .collect();
    let order = order::order(&needs, |node, need| {
        matches!(nodes[node], Node::Relation(..)) && matches!(nodes[need], Node::Routine(..))
    });
    let deferred = order.deferred.into_iter().filter_map(|ix| match nodes[ix] {
        Node::Relation(schema, relation) => Some(name_of(schema, relation)),
        _ => None,
    });
    let deferred = deferred.collect();
    let nodes = order.nodes.into_iter().map(|ix| nodes[ix]).collect();
    (nodes, deferred)
}

/// The name for SQL, with quotes where they are needed.
fn id(name: &str) -> String {
    PostgresDialect.identifier(name)
}

fn literal(text: &str) -> String {
    PostgresDialect.quote_literal(text)
}

fn qualified(name: &ObjectName) -> String {
    match name.schema.is_empty() {
        true => id(&name.name),
        false => format!("{}.{}", id(&name.schema), id(&name.name)),
    }
}

fn name_of(schema: &Schema, relation: &Relation) -> ObjectName {
    ObjectName::new(schema.name.clone(), relation.name.clone())
}

fn ids(names: &[String]) -> String {
    let names: Vec<_> = names.iter().map(|name| id(name)).collect();
    names.join(", ")
}

fn relation_word(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Table | RelationKind::PartitionedTable => "TABLE",
        RelationKind::View => "VIEW",
        RelationKind::MaterializedView => "MATERIALIZED VIEW",
        RelationKind::ForeignTable => "FOREIGN TABLE",
    }
}

/// `FUNCTION` doesn't work for aggregates, `ROUTINE` does.
fn routine_word(kind: RoutineKind) -> &'static str {
    match kind {
        RoutineKind::Function | RoutineKind::Window => "FUNCTION",
        RoutineKind::Procedure => "PROCEDURE",
        RoutineKind::Aggregate => "ROUTINE",
    }
}

/// `fillfactor=70` as `fillfactor = 70`, with quotes where they are needed.
fn parameters(options: &[String]) -> String {
    let options = options.iter().map(|option| {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        let plain = value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
        match plain && !value.is_empty() {
            true => format!("{name} = {value}"),
            false => format!("{name} = {}", literal(value)),
        }
    });
    options.collect::<Vec<_>>().join(", ")
}

/// ` OPTIONS (name 'value')`, or nothing.
fn foreign_options(options: &[String]) -> String {
    if options.is_empty() {
        return String::new();
    }
    let options = options.iter().map(|option| {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        format!("{} {}", id(name), literal(value))
    });
    format!(" OPTIONS ({})", options.collect::<Vec<_>>().join(", "))
}

/// The expression in parentheses, unless it is already.
fn wrapped(expression: &str) -> String {
    let mut depth = 0;
    let rules = PostgresDialect.lex_rules();
    let symbols = tokens(expression, rules).filter(|token| token.kind == TokenKind::Symbol);
    for token in symbols {
        match &expression[token.range.clone()] {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            if expression.starts_with('(') && token.range.end == expression.len() {
                return expression.to_owned();
            }
            break;
        }
    }
    format!("({expression})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_get_parentheses_once() {
        assert_eq!(wrapped("a"), "(a)");
        assert_eq!(wrapped("(a > 1)"), "(a > 1)");
        assert_eq!(wrapped("(a) OR (b)"), "((a) OR (b))");
        assert_eq!(wrapped("(a = ')')"), "(a = ')')");
        assert_eq!(wrapped("f(a)"), "(f(a))");
    }

    #[test]
    fn parameters_are_quoted_where_needed() {
        let options = ["fillfactor=70", "a=-1", "b=x y", "c="].map(str::to_owned);
        assert_eq!(
            parameters(&options),
            "fillfactor = 70, a = -1, b = 'x y', c = ''"
        );
        assert_eq!(foreign_options(&options[2..3]), " OPTIONS (b 'x y')");
        assert_eq!(foreign_options(&[]), "");
    }

    #[test]
    fn grants_are_grouped_by_role() {
        let catalog = Catalog::default();
        let mut writer = Writer::new(&catalog, Options::default());
        let grant = |role: Option<&str>, privilege: &str, grantable| Grant {
            role: role.map(str::to_owned),
            privilege: privilege.to_owned(),
            grantable,
        };
        let privileges = Privileges {
            granted: vec![
                grant(None, "SELECT", false),
                grant(Some("Ann"), "INSERT", false),
                grant(Some("Ann"), "SELECT", true),
                grant(Some("Ann"), "UPDATE", false),
            ],
            revoked: vec![grant(None, "EXECUTE", false)],
            unread: false,
        };
        writer.privileges(Stage::Create, "x", &privileges);
        let sql: Vec<_> = writer
            .finish()
            .steps
            .into_iter()
            .map(|step| step.sql)
            .collect();
        assert_eq!(
            sql,
            [
                "REVOKE EXECUTE ON x FROM PUBLIC",
                "GRANT SELECT ON x TO PUBLIC",
                "GRANT INSERT, UPDATE ON x TO \"Ann\"",
                "GRANT SELECT ON x TO \"Ann\" WITH GRANT OPTION",
            ]
        );
    }

    #[test]
    fn drops() {
        let name = ObjectName::new("s", "Order");
        let drop = |kind, detail: Option<&str>| {
            let mut object = ObjectRef::new(kind, name.clone());
            object.detail = detail.map(str::to_owned);
            PostgresDdl.drop(&object)
        };
        assert_eq!(
            drop(ObjectKind::Relation(RelationKind::MaterializedView), None),
            "DROP MATERIALIZED VIEW s.\"Order\""
        );
        assert_eq!(drop(ObjectKind::Index, Some("i")), "DROP INDEX s.i");
        assert_eq!(
            drop(
                ObjectKind::Routine(RoutineKind::Function),
                Some("integer, text")
            ),
            "DROP FUNCTION s.\"Order\"(integer, text)"
        );
        assert_eq!(
            drop(ObjectKind::Column, Some("id")),
            "ALTER TABLE s.\"Order\" DROP COLUMN id"
        );
    }
}
