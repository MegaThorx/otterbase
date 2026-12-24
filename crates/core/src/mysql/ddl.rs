//! DDL for MySQL 8 and MariaDB. Both write definitions in much the same way,
//! and where they don't, the catalog already holds the words of its server.
//!
//! Running a script on a server without these databases gives the same catalog
//! again; `tests/mysql/ddl.rs` checks that.

mod action;
mod alter;
mod objects;
mod parts;
mod project;
mod table;

use std::collections::{HashMap, HashSet};

use super::dialect::{MySqlDialect, RULES};
use crate::{
    Dialect as _,
    catalog::*,
    ddl::{
        Action, Change, Code, DdlWriter, Features, Options, Part, Plan, PlanStep, Renames,
        RoutineHeader, Script, Step, TextChange, TextHeader, order,
    },
    dialect::{Token, TokenKind, tokens},
};
use project::{Names, Reach};

/// In [`Relation::options`]: old rows are kept.
pub(super) const VERSIONED: &str = "WITH SYSTEM VERSIONING";
/// In [`Column::options`]: but not because of this column.
pub(super) const NOT_VERSIONED: &str = "WITHOUT SYSTEM VERSIONING";

/// The usual ones first, and what only MariaDB has last.
const TYPES: [&str; 41] = [
    "int",
    "bigint",
    "varchar(255)",
    "text",
    "tinyint(1)",
    "decimal(10,2)",
    "datetime",
    "timestamp",
    "date",
    "json",
    "int unsigned",
    "bigint unsigned",
    "tinyint",
    "smallint",
    "mediumint",
    "double",
    "float",
    "char(1)",
    "tinytext",
    "mediumtext",
    "longtext",
    "enum('a','b')",
    "set('a','b')",
    "time",
    "year",
    "binary(16)",
    "varbinary(255)",
    "blob",
    "tinyblob",
    "mediumblob",
    "longblob",
    "bit(1)",
    "geometry",
    "point",
    "linestring",
    "polygon",
    "geometrycollection",
    "uuid",
    "inet4",
    "inet6",
    "vector(4)",
];
const ONLY_MARIADB: usize = 4;

/// Otherwise a change waits for a year while somebody reads the table, and
/// everybody else waits behind it.
const FOR_SESSION: &str = "set session lock_wait_timeout = \
     cast(least(@@session.lock_wait_timeout, 10) as signed), \
     session innodb_lock_wait_timeout = \
     cast(least(@@session.innodb_lock_wait_timeout, 10) as signed)";

/// Without strict mode, a value that doesn't fit is changed until it does.
/// Only for tables, as routines and the like keep the mode they are made in.
const STRICTLY: (&str, &str) = (
    "set @otterbase_sql_mode = @@session.sql_mode, \
     session sql_mode = concat(@@session.sql_mode, ',STRICT_ALL_TABLES')",
    "set session sql_mode = @otterbase_sql_mode",
);

const MODE: &str = "sql_mode";

fn is_for_table(sql: &str) -> bool {
    ["ALTER TABLE ", "CREATE TABLE "]
        .iter()
        .any(|word| sql.starts_with(word))
}

const FEATURES: Features = Features {
    databases: false,
    owners: false,
    exact_names: false,
    cascade: false,
    materialized_views: false,
    trigger_functions: false,
    rules: false,
    policies: false,
    events: true,
    types: false,
    extensions: false,
    partition_tables: false,
    deferrable: false,
    exclusions: false,
    idle_checks: true,
    unique_constraints: false,
    partial_indexes: false,
    concurrent_indexes: false,
    idle_indexes: true,
    identity: false,
    column_order: true,
    hidden_columns: true,
    nullable_keys: false,
    schemas: true,
    empties_by_delete: false,
    routines: true,
    included_columns: false,
    deferrable_foreign_keys: false,
    unnamed_constraints: false,
    key_type: "bigint",
    untyped_columns: false,
    table_options: &[],
    view_columns: false,
    overloads: false,
    shared_key_names: true,
    engines: &["InnoDB", "MyISAM", "MEMORY", "ARCHIVE", "CSV"],
    sequences: &[],
    largest_number: i64::MAX,
    defaults: &[
        "NULL",
        "CURRENT_TIMESTAMP",
        "CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP",
        "(uuid())",
        "0",
        "''",
    ],
    collations: &[
        "utf8mb4_0900_ai_ci",
        "utf8mb4_0900_as_cs",
        "utf8mb4_0900_bin",
        "utf8mb4_unicode_ci",
        "utf8mb4_general_ci",
        "utf8mb4_bin",
        "latin1_swedish_ci",
        "ascii_general_ci",
        "ascii_bin",
    ],
};

const ON_MARIADB: Features = Features {
    idle_checks: false,
    engines: &["InnoDB", "Aria", "MyISAM", "MEMORY", "ARCHIVE", "CSV"],
    sequences: &["tinyint", "smallint", "mediumint", "int", "bigint"],
    // One less than fits.
    largest_number: i64::MAX - 1,
    collations: &[
        "utf8mb4_uca1400_ai_ci",
        "utf8mb4_uca1400_as_cs",
        "utf8mb4_unicode_ci",
        "utf8mb4_general_ci",
        "utf8mb4_bin",
        "latin1_swedish_ci",
        "ascii_general_ci",
        "ascii_bin",
    ],
    ..FEATURES
};

/// For one of the two servers.
pub struct MySqlDdl {
    is_maria: bool,
}

pub(super) static MYSQL: MySqlDdl = MySqlDdl { is_maria: false };
pub(super) static MARIADB: MySqlDdl = MySqlDdl { is_maria: true };

impl DdlWriter for MySqlDdl {
    fn create(&self, catalog: &Catalog, object: &ObjectRef, options: Options) -> Option<Script> {
        let mut writer = Writer::new(options);
        let schema = catalog.schema(&object.name.schema).map(|schema| &**schema);
        let name = &object.name.name;
        match object.kind {
            ObjectKind::Schema => writer.schemas(&[schema?]),
            ObjectKind::Relation(_) => {
                let relation = schema?.relation(name)?;
                match relation.kind {
                    RelationKind::View => writer.view(&object.name, relation)?,
                    _ => writer.table(&object.name, relation, true),
                }
                writer.reactions(&object.name, relation);
            }
            ObjectKind::Routine(_) => {
                let signature = object.detail.as_deref().unwrap_or_default();
                let routine = schema?.routine(object.kind, name, signature)?;
                writer.routine(&object.name, routine)?;
            }
            ObjectKind::Sequence => writer.sequence(&object.name, schema?.sequence(name)?),
            ObjectKind::Event => writer.event(&object.name, schema?.event(name)?),
            ObjectKind::Role => {
                let mut roles = catalog.server.as_deref()?.roles.iter();
                writer.role(roles.find(|role| role.name == *name)?);
            }
            kind if kind.is_part() => writer.part(object, schema?.relation(name)?)?,
            _ => return None,
        }
        Some(writer.finish())
    }

    fn create_all(&self, catalog: &Catalog, options: Options) -> Script {
        let mut writer = Writer::new(options);
        let schemas = catalog.schemas.iter().map(|schema| &**schema);
        let schemas: Vec<_> = schemas.filter(|s| !s.system && s.loaded).collect();
        writer.schemas(&schemas);
        writer.finish()
    }

    fn drop(&self, object: &ObjectRef) -> String {
        drop(object)
    }

    fn column(&self, column: &Column) -> String {
        self::column(column, None, true)
    }

    fn name(&self, name: &ObjectName) -> String {
        qualified(name)
    }

    fn features(&self) -> Features {
        if self.is_maria { ON_MARIADB } else { FEATURES }
    }

    fn has_comment(&self, kind: ObjectKind) -> bool {
        match kind {
            ObjectKind::Relation(kind) => kind != RelationKind::View,
            ObjectKind::Schema => self.is_maria,
            ObjectKind::Index
            | ObjectKind::Column
            | ObjectKind::Routine(_)
            | ObjectKind::Sequence
            | ObjectKind::Event => true,
            _ => false,
        }
    }

    /// Everything would have to move to another database one by one.
    fn can_rename(&self, kind: ObjectKind) -> bool {
        !matches!(kind, ObjectKind::Schema | ObjectKind::Database)
    }

    fn can_alter(&self) -> bool {
        true
    }

    fn alter(&self, change: Change<'_>) -> Option<Plan> {
        Some(alter::alter(change, self.is_maria))
    }

    fn act(&self, action: &Action<'_>) -> Vec<PlanStep> {
        action::act(action)
    }

    fn rename(&self, catalog: &Catalog, renames: &Renames) -> Catalog {
        Names::new(renames, self.is_maria).project(catalog, Reach::All)
    }

    fn keep_owners(&self, now: &Catalog, wanted: &Catalog) -> Option<Catalog> {
        Some(objects::keep_definers(now, wanted))
    }

    fn text_header(&self, sql: &str) -> Option<TextHeader> {
        objects::text_header(sql)
    }

    fn save_text(&self, change: &TextChange<'_>) -> Option<Result<Plan, String>> {
        Some(objects::save_text(change, self.is_maria))
    }

    fn type_names(&self) -> &'static [&'static str] {
        match self.is_maria {
            true => &TYPES[..],
            false => &TYPES[..TYPES.len() - ONLY_MARIADB],
        }
    }

    fn index_methods(&self) -> &'static [&'static str] {
        match self.is_maria {
            true => &["btree", "hash", "fulltext", "spatial", "vector"],
            false => &["btree", "hash", "fulltext", "spatial"],
        }
    }

    fn define(&self, part: Part<'_>) -> String {
        match part {
            Part::ForeignKey(key) => parts::foreign_key(key),
            Part::Constraint(constraint) => parts::constraint(constraint),
            Part::Index(table, index) => parts::index(table, index, self.is_maria),
            // Neither server has them.
            Part::Policy(..) => String::new(),
        }
    }

    fn canonical_type(&self, name: &str) -> String {
        parts::canonical_type(name, self.is_maria)
    }

    fn plain_name(&self, expression: &str) -> Option<String> {
        parts::plain_name(expression)
    }

    fn index_keys(&self, sql: &str) -> Vec<IndexKey> {
        parts::index_keys(sql)
    }

    fn index_key(&self, key: &IndexKey) -> String {
        parts::index_key(key)
    }

    fn routine_header(&self, sql: &str) -> Option<RoutineHeader> {
        parts::routine_header(sql)
    }

    fn code(&self, definition: &str) -> Option<Code> {
        objects::code(definition)
    }

    fn unread_code(&self) -> Option<&'static str> {
        Some(UNREAD_CODE)
    }

    fn for_session(&self) -> Option<&'static str> {
        Some(FOR_SESSION)
    }

    fn around(&self, step: &Step) -> Option<(&'static str, &'static str)> {
        is_for_table(&step.sql).then_some(STRICTLY)
    }

    fn read_name(&self, sql: &str) -> Option<ObjectName> {
        let tokens: Vec<Token> = tokens(sql, &RULES).collect();
        let name = |token: &Token| {
            let is_name = matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier);
            let text = &sql[token.range.clone()];
            // With ANSI_QUOTES, double quotes hold names too. Without, a string.
            (is_name && token.finished && !text.starts_with('"')).then(|| bare(text))
        };
        match tokens.as_slice() {
            [own] => Some(ObjectName::new("", name(own)?)),
            [schema, dot, own] if &sql[dot.range.clone()] == "." => {
                Some(ObjectName::new(name(schema)?, name(own)?))
            }
            _ => None,
        }
    }
}

const UNREAD_CODE: &str = "\
select routine_schema, routine_name from information_schema.routines
where routine_definition is null and routine_type in ('FUNCTION', 'PROCEDURE')
    and routine_schema not in ('information_schema', 'mysql', 'performance_schema', 'sys')
union all
select table_schema, table_name from information_schema.views
where view_definition = ''
    and table_schema not in ('information_schema', 'mysql', 'performance_schema', 'sys')
order by 1, 2";

fn drop(object: &ObjectRef) -> String {
    let name = qualified(&object.name);
    let detail = object.detail.as_deref().unwrap_or_default();
    let part = quoted(detail);
    match object.kind {
        ObjectKind::Schema | ObjectKind::Database => {
            format!("DROP DATABASE {}", quoted(object.short_name()))
        }
        ObjectKind::Relation(RelationKind::View) => format!("DROP VIEW {name}"),
        ObjectKind::Relation(_) => format!("DROP TABLE {name}"),
        ObjectKind::Column => format!("ALTER TABLE {name} DROP COLUMN {part}"),
        ObjectKind::Constraint | ObjectKind::Index if detail == "PRIMARY" => {
            format!("ALTER TABLE {name} DROP PRIMARY KEY")
        }
        ObjectKind::Constraint => format!("ALTER TABLE {name} DROP CONSTRAINT {part}"),
        ObjectKind::ForeignKey => format!("ALTER TABLE {name} DROP FOREIGN KEY {part}"),
        ObjectKind::Index => format!("DROP INDEX {part} ON {name}"),
        ObjectKind::Trigger => {
            let trigger = ObjectName::new(object.name.schema.clone(), detail);
            format!("DROP TRIGGER {}", qualified(&trigger))
        }
        ObjectKind::Routine(RoutineKind::Procedure) => format!("DROP PROCEDURE {name}"),
        ObjectKind::Routine(_) => format!("DROP FUNCTION {name}"),
        ObjectKind::Event => format!("DROP EVENT {name}"),
        ObjectKind::Role => {
            let word = if is_user(&object.name.name) {
                "USER"
            } else {
                "ROLE"
            };
            format!("DROP {word} {}", account(&object.name.name))
        }
        // The rest is something that neither server has.
        kind => format!("DROP {} {name}", kind.label().to_uppercase()),
    }
}

/// When a statement runs. Within a stage, statements stay in the order in
/// which they were written. The bodies of routines, triggers, and events may
/// name what isn't there yet, but views may not.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Schemas,
    /// Defaults of columns can take numbers from them.
    Sequences,
    Tables,
    ForeignKeys,
    Routines,
    Views,
    /// Triggers and events. Last, since they could run at once.
    Reactions,
    Privileges,
}

/// Names and values that the session needs for a statement.
type Settings = Vec<(String, String)>;

struct Writer {
    options: Options,
    steps: Vec<(Stage, Step, Settings)>,
    /// The object that is being written.
    object: ObjectRef,
}

/// Puts statements between the steps that set the session to what each of them
/// needs, and back at the end. A change of a table never gets the mode of a
/// routine before it: without strict mode, values would be changed to fit.
fn with_settings<T>(
    all: Vec<(T, Settings)>,
    object: impl Fn(&T) -> &ObjectRef,
    sql: impl Fn(&T) -> &str,
    make: impl Fn(ObjectRef, String) -> T,
) -> Vec<T> {
    let mut used: Vec<String> = Vec::new();
    for (name, _) in all.iter().flat_map(|(_, settings)| settings) {
        if !used.contains(name) {
            used.push(name.clone());
        }
    }
    let list = |write: &dyn Fn(&String) -> String| {
        let parts: Vec<_> = used.iter().map(write).collect();
        format!("SET {}", parts.join(", "))
    };
    let restore = list(&|name| format!("{name} = @old_{name}"));
    let mut keep = Some(list(&|name| format!("@old_{name} = @@{name}")));

    let mut steps: Vec<T> = Vec::with_capacity(all.len());
    let mut current: HashMap<String, String> = HashMap::new();
    for (step, settings) in all {
        let mut changes = Vec::new();
        let has_mode = settings.iter().any(|(name, _)| name == MODE);
        if !has_mode && is_for_table(sql(&step)) && current.remove(MODE).is_some() {
            changes.push(format!("{MODE} = @old_{MODE}"));
        }
        for (name, value) in settings {
            if current.get(&name) != Some(&value) {
                changes.push(format!("{name} = {}", literal(&value)));
                current.insert(name, value);
            }
        }
        if !changes.is_empty() {
            let object = object(&step).clone();
            steps.extend(keep.take().map(|sql| make(object.clone(), sql)));
            steps.push(make(object, format!("SET {}", changes.join(", "))));
        }
        steps.push(step);
    }
    if let (false, Some(last)) = (used.is_empty(), steps.last()) {
        let object = object(last).clone();
        steps.push(make(object, restore));
    }
    steps
}

/// Something that none of the statements has in it.
fn free_delimiter<'a>(statements: impl Iterator<Item = &'a str> + Clone) -> Option<&'static str> {
    let ends = ["//", "$$", ";;", "//$$//", "$$//$$"];
    let is_free = |end: &&str| !statements.clone().any(|sql| sql.contains(*end));
    ends.into_iter().find(is_free)
}

impl Writer {
    fn new(options: Options) -> Self {
        Self {
            options,
            steps: Vec::new(),
            object: ObjectRef::schema(""),
        }
    }

    fn write(&mut self, stage: Stage, sql: String) {
        self.write_with(stage, sql, &[]);
    }

    /// `settings` are those the session must have for this statement, such as
    /// `sql_mode=ANSI_QUOTES`.
    fn write_with(&mut self, stage: Stage, sql: String, settings: &[String]) {
        let settings = settings.iter().filter_map(|setting| {
            let (name, value) = setting.split_once('=')?;
            Some((name.to_owned(), value.to_owned()))
        });
        let object = self.object.clone();
        self.steps
            .push((stage, Step { object, sql }, settings.collect()));
    }

    fn finish(mut self) -> Script {
        // The sort keeps the order within a stage.
        self.steps.sort_by_key(|(stage, ..)| *stage);
        let steps = self.steps.into_iter();
        let steps = with_settings(
            steps.map(|(_, step, settings)| (step, settings)).collect(),
            |step| &step.object,
            |step| &step.sql,
            |object, sql| Step { object, sql },
        );
        Script {
            delimiter: free_delimiter(steps.iter().map(|step| step.sql.as_str())),
            steps,
        }
    }

    fn schemas(&mut self, schemas: &[&Schema]) {
        let mut views = Vec::new();
        for schema in schemas {
            let named = |name: &str| ObjectName::new(schema.name.clone(), name);
            self.object = ObjectRef::schema(schema.name.clone());
            let mut sql = format!("CREATE DATABASE {}", quoted(&schema.name));
            if let Some(collation) = &schema.collation {
                sql += &format!(" COLLATE {collation}");
            }
            if let Some(comment) = schema.comment.as_ref().filter(|_| self.options.comments) {
                sql += &format!(" COMMENT {}", literal(comment));
            }
            self.write(Stage::Schemas, sql);
            self.privileges(
                &format!("{}.*", quoted(&schema.name)),
                "",
                &schema.privileges,
            );
            for sequence in &schema.sequences {
                self.sequence(&named(&sequence.name), sequence);
            }
            for relation in &schema.relations {
                let name = named(&relation.name);
                match relation.kind {
                    RelationKind::View => views.push((name.clone(), relation)),
                    _ => self.table(&name, relation, false),
                }
                self.reactions(&name, relation);
            }
            for routine in &schema.routines {
                // Without its text, there is nothing to write.
                let _ = self.routine(&named(&routine.name), routine);
            }
            for event in &schema.events {
                self.event(&named(&event.name), event);
            }
        }
        let places: HashMap<_, _> = views.iter().enumerate().map(|(ix, v)| (&v.0, ix)).collect();
        let needs: Vec<Vec<usize>> = views
            .iter()
            .map(|(_, view)| {
                let needs = view.depends_on.iter();
                let needs = needs.filter(|object| matches!(object.kind, ObjectKind::Relation(_)));
                needs
                    .filter_map(|object| places.get(&object.name).copied())
                    .collect()
            })
            .collect();
        for ix in order::order(&needs, |_, _| true).nodes {
            let (name, view) = &views[ix];
            let _ = self.view(name, view);
        }
    }

    /// `single` keeps everything in one statement, which is easier to read,
    /// but only works if the tables it refers to are there.
    fn table(&mut self, name: &ObjectName, table: &Relation, single: bool) {
        self.object = ObjectRef::new(ObjectKind::Relation(table.kind), name.clone());
        let comments = self.options.comments;
        let mut lines: Vec<_> = table
            .columns
            .iter()
            .map(|column| {
                let mut checks = table.constraints.iter();
                let check = checks.find(|check| is_inline(check) && check.name == column.name);
                self::column(column, check, comments)
            })
            .collect();
        let primary_first = |index: &&Index| !index.primary;
        let mut indexes: Vec<_> = table.indexes.iter().collect();
        indexes.sort_by_key(primary_first);
        lines.extend(indexes.into_iter().map(|index| key(table, index, comments)));
        if let Some((start, end)) = period(table) {
            lines.push(format!(
                "PERIOD FOR SYSTEM_TIME ({}, {})",
                quoted(start),
                quoted(end)
            ));
        }
        let checks = table.constraints.iter();
        let checks = checks.filter(|c| c.kind == ConstraintKind::Check && !is_inline(c));
        let checks = checks.map(|check| (&check.name, &check.definition));
        lines.extend(checks.map(|(name, sql)| format!("{}{sql}", constraint_name(name))));
        let foreign = table.foreign_keys.iter();
        let foreign: Vec<_> = foreign
            .map(|key| format!("{}{}", constraint_name(&key.name), key.definition))
            .collect();
        if single {
            lines.extend(foreign.iter().cloned());
        }
        let mut sql = format!(
            "CREATE TABLE {} (\n  {}\n)",
            qualified(name),
            lines.join(",\n  ")
        );
        for option in &table.options {
            sql.push(' ');
            match option.split_once('=') {
                Some((name, value)) => sql += &format!("{}={value}", name.to_uppercase()),
                None => sql += option,
            }
        }
        if let Some(comment) = table.comment.as_ref().filter(|_| comments) {
            sql += &format!(" COMMENT={}", literal(comment));
        }
        if let Some(partitions) = &table.partitions {
            sql += &format!("\n{partitions}");
        }
        // Old tables have defaults that a strict server doesn't take any more.
        let mut defaults = table.columns.iter().filter_map(|c| c.default.as_ref());
        let mode = "sql_mode=ALLOW_INVALID_DATES,NO_ENGINE_SUBSTITUTION".to_owned();
        let settings = defaults.any(|d| has_zero_date(d)).then_some(mode);
        self.write_with(Stage::Tables, sql, settings.as_slice());
        if !single && !foreign.is_empty() {
            let keys: Vec<_> = foreign.iter().map(|key| format!("ADD {key}")).collect();
            let sql = format!("ALTER TABLE {}\n  {}", qualified(name), keys.join(",\n  "));
            self.write(Stage::ForeignKeys, sql);
        }
    }

    fn view(&mut self, name: &ObjectName, view: &Relation) -> Option<()> {
        self.object = ObjectRef::new(ObjectKind::Relation(view.kind), name.clone());
        let query = view.definition.as_ref()?;
        let option = |name: &str| {
            let mut options = view.options.iter();
            options.find_map(|option| option.strip_prefix(name)?.strip_prefix('='))
        };
        let mut sql = "CREATE ".to_owned();
        if let Some(algorithm) = option("algorithm") {
            sql += &format!("ALGORITHM={algorithm} ");
        }
        if self.options.owners && !view.owner.is_empty() {
            sql += &definer(&view.owner);
        }
        if let Some(security) = option("security") {
            sql += &format!("SQL SECURITY {security} ");
        }
        sql += &format!("VIEW {}", qualified(name));
        let columns: Vec<_> = view.columns.iter().map(|c| c.name.as_str()).collect();
        // MySQL leaves them out of the query if they were listed before it.
        if result_names(query).is_none_or(|names| names != columns) {
            let columns: Vec<_> = columns.into_iter().map(quoted).collect();
            sql += &format!(" ({})", columns.join(", "));
        }
        sql += &format!(" AS\n{query}");
        if let Some(check) = option("check_option") {
            sql += &format!("\nWITH {check} CHECK OPTION");
        }
        let settings = view.options.iter();
        let settings: Vec<_> = settings
            .filter(|option| option.starts_with("collation_connection="))
            .cloned()
            .collect();
        self.write_with(Stage::Views, sql, &settings);
        Some(())
    }

    /// Triggers and privileges of a table or view.
    fn reactions(&mut self, name: &ObjectName, relation: &Relation) {
        self.object = ObjectRef::new(ObjectKind::Relation(relation.kind), name.clone());
        for trigger in &relation.triggers {
            self.trigger(trigger);
        }
        let target = qualified(name);
        self.privileges(&target, "", &relation.privileges);
        for column in &relation.columns {
            let names = format!(" ({})", quoted(&column.name));
            self.privileges(&target, &names, &column.privileges);
        }
    }

    fn trigger(&mut self, trigger: &Trigger) {
        let sql = self.defined(&trigger.definition, None);
        self.write_with(Stage::Reactions, sql, &trigger.settings);
    }

    fn routine(&mut self, name: &ObjectName, routine: &Routine) -> Option<()> {
        let kind = ObjectKind::Routine(routine.kind);
        self.object = ObjectRef::new(kind, name.clone()).with_detail(&routine.signature);
        let sql = self.defined(routine.definition.as_ref()?, routine.comment.as_deref());
        self.write_with(Stage::Routines, sql, &routine.settings);
        let target = match routine.kind {
            RoutineKind::Procedure => format!("PROCEDURE {}", qualified(name)),
            _ => format!("FUNCTION {}", qualified(name)),
        };
        self.privileges(&target, "", &routine.privileges);
        Some(())
    }

    fn event(&mut self, name: &ObjectName, event: &Event) {
        self.object = ObjectRef::new(ObjectKind::Event, name.clone());
        let sql = self.defined(&event.definition, event.comment.as_deref());
        self.write_with(Stage::Reactions, sql, &event.settings);
    }

    /// A finished definition, without what isn't asked for.
    fn defined(&self, definition: &str, comment: Option<&str>) -> String {
        let mut sql = definition.to_owned();
        if !self.options.owners {
            sql = without_definer(&sql);
        }
        if let Some(comment) = comment.filter(|_| !self.options.comments) {
            sql = sql.replacen(&format!("\nCOMMENT {}", literal(comment)), "", 1);
        }
        sql
    }

    fn sequence(&mut self, name: &ObjectName, sequence: &Sequence) {
        self.object = ObjectRef::new(ObjectKind::Sequence, name.clone());
        let mut sql = format!("CREATE SEQUENCE {}", qualified(name));
        if sequence.type_name != "bigint" {
            sql += &format!(" AS {}", sequence.type_name);
        }
        sql += &format!(
            " START WITH {} MINVALUE {} MAXVALUE {} INCREMENT BY {} CACHE {}",
            sequence.start, sequence.min, sequence.max, sequence.increment, sequence.cache
        );
        if sequence.cycles {
            sql += " CYCLE";
        }
        if let Some(comment) = sequence.comment.as_ref().filter(|_| self.options.comments) {
            sql += &format!(" COMMENT={}", literal(comment));
        }
        self.write(Stage::Sequences, sql);
    }

    fn role(&mut self, role: &Role) {
        self.object = ObjectRef::server(ObjectKind::Role, role.name.clone());
        let name = account(&role.name);
        self.write(
            Stage::Schemas,
            match is_user(&role.name) {
                false => format!("CREATE ROLE {name}"),
                true => {
                    let limit = role.connection_limit;
                    let limit = limit.map(|limit| format!(" WITH MAX_USER_CONNECTIONS {limit}"));
                    // Without a password anybody could log in.
                    format!(
                        "/* The server doesn't give passwords away. To let the user log in: \
                         ALTER USER {} IDENTIFIED BY '...' ACCOUNT UNLOCK */\n\
                         CREATE USER {name}{} ACCOUNT LOCK",
                        name.replace("*/", "* /"),
                        limit.unwrap_or_default()
                    )
                }
            },
        );
        for membership in &role.memberships {
            let group = account(&membership.role);
            self.write(Stage::Schemas, format!("GRANT {group} TO {name}"));
        }
        self.privileges("*.*", "", &role.privileges);
    }

    /// `columns` is empty or such as `` (`id`)``.
    fn privileges(&mut self, target: &str, columns: &str, privileges: &Privileges) {
        if !self.options.privileges {
            return;
        }
        let mut groups: Vec<(&Grant, Vec<String>)> = Vec::new();
        for grant in &privileges.granted {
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
            let option = if grant.grantable {
                " WITH GRANT OPTION"
            } else {
                ""
            };
            let role = account(grant.role.as_deref().unwrap_or_default());
            let names = names.join(", ");
            self.write(
                Stage::Privileges,
                format!("GRANT {names} ON {target} TO {role}{option}"),
            );
        }
    }

    /// One part of a table, as it would be added to it.
    fn part(&mut self, object: &ObjectRef, relation: &Relation) -> Option<()> {
        self.object = object.clone();
        let detail = object.detail.as_deref()?;
        let table = qualified(&object.name);
        let index = relation.indexes.iter().find(|index| index.name == detail);
        let add = match object.kind {
            ObjectKind::Column => {
                let column = relation.column(detail)?;
                let mut checks = relation.constraints.iter();
                let check = checks.find(|check| is_inline(check) && check.name == detail);
                format!(
                    "COLUMN {}",
                    self::column(column, check, self.options.comments)
                )
            }
            ObjectKind::ForeignKey => {
                let mut keys = relation.foreign_keys.iter();
                let key = keys.find(|key| key.name == detail)?;
                format!("CONSTRAINT {} {}", quoted(detail), key.definition)
            }
            ObjectKind::Constraint => {
                let mut constraints = relation.constraints.iter();
                let constraint = constraints.find(|c| c.name == detail)?;
                match constraint.kind {
                    ConstraintKind::Check => {
                        format!("CONSTRAINT {} {}", quoted(detail), constraint.definition)
                    }
                    _ => key(relation, index?, self.options.comments),
                }
            }
            ObjectKind::Index => key(relation, index?, self.options.comments),
            ObjectKind::Trigger => {
                let mut triggers = relation.triggers.iter();
                self.trigger(triggers.find(|trigger| trigger.name == detail)?);
                return Some(());
            }
            _ => return None,
        };
        self.write(Stage::Tables, format!("ALTER TABLE {table} ADD {add}"));
        Some(())
    }
}

/// `` CONSTRAINT `name` `` with a space behind it, or nothing.
fn constraint_name(name: &str) -> String {
    match name.is_empty() {
        true => String::new(),
        false => format!("CONSTRAINT {} ", quoted(name)),
    }
}

/// Whether a check was written along with a column of the same name.
fn is_inline(check: &Constraint) -> bool {
    check.kind == ConstraintKind::Check && check.columns == [check.name.as_str()]
}

/// A default such as `'0000-00-00'`.
fn has_zero_date(default: &str) -> bool {
    let date = default.strip_prefix('\'').unwrap_or_default().as_bytes();
    date.len() > 10
        && date[4] == b'-'
        && (date[5..].starts_with(b"00-") || date[7..].starts_with(b"-00"))
}

fn column(column: &Column, check: Option<&Constraint>, comments: bool) -> String {
    let mut sql = format!("{} {}", quoted(&column.name), column.type_name);
    if let Some(collation) = &column.collation {
        sql += &format!(" COLLATE {collation}");
    }
    let mut takes_null = true;
    match &column.generated {
        Generated::Stored(row) if matches!(row.as_str(), "ROW START" | "ROW END") => {
            sql += &format!(" GENERATED ALWAYS AS {row}");
            takes_null = false;
        }
        Generated::Stored(expression) => {
            sql += &format!(" GENERATED ALWAYS AS ({expression}) STORED");
        }
        Generated::Virtual(expression) => {
            sql += &format!(" GENERATED ALWAYS AS ({expression}) VIRTUAL");
        }
        _ => {}
    }
    if !column.nullable && takes_null {
        sql += " NOT NULL";
    } else if takes_null && column.type_name.starts_with("timestamp") {
        // Older servers take it for NOT NULL otherwise.
        sql += " NULL";
    }
    if let Some(default) = &column.default {
        // `ON UPDATE` alone comes with a default that isn't one.
        match default.strip_prefix("NULL ").filter(|_| !column.nullable) {
            Some(on_update) => sql += &format!(" {on_update}"),
            None => sql += &format!(" DEFAULT {default}"),
        }
    }
    if matches!(
        column.generated,
        Generated::IdentityByDefault | Generated::IdentityAlways
    ) {
        sql += " AUTO_INCREMENT";
    }
    for option in &column.options {
        sql += &format!(" {option}");
    }
    if let Some(comment) = column.comment.as_ref().filter(|_| comments) {
        sql += &format!(" COMMENT {}", literal(comment));
    }
    if let Some(check) = check {
        sql += &format!(" {}", check.definition);
    }
    sql
}

/// An index as it stands in `CREATE TABLE`.
fn key(table: &Relation, index: &Index, comments: bool) -> String {
    // Without one, the server thinks of something.
    let name = match index.name.is_empty() {
        true => String::new(),
        false => format!("{} ", quoted(&index.name)),
    };
    // Behind the name of the table, in whatever form.
    let start = tokens(&index.definition, &RULES)
        .map(|token| token.range)
        .find(|range| &index.definition[range.clone()] == "(")
        .map_or(0, |range| range.start);
    let mut rest = &index.definition[start..];
    if let Some(comment) = index.comment.as_ref().filter(|_| !comments) {
        let clause = format!(" COMMENT {}", literal(comment));
        rest = rest.strip_suffix(clause.as_str()).unwrap_or(rest);
    }
    // What goes without saying for this kind of table.
    let in_memory = table.options.iter().any(|option| option == "engine=MEMORY");
    let usual = if in_memory {
        " USING HASH"
    } else {
        " USING BTREE"
    };
    let rest = rest.replacen(usual, "", 1);
    match (index.primary, index.unique, index.method.as_str()) {
        (true, ..) => format!("PRIMARY KEY {rest}"),
        (_, true, _) => format!("UNIQUE KEY {name}{rest}"),
        (_, _, method @ ("fulltext" | "spatial" | "vector")) => {
            format!("{} KEY {name}{rest}", method.to_uppercase())
        }
        _ => format!("KEY {name}{rest}"),
    }
}

/// The columns that say from when to when a row was valid.
fn period(table: &Relation) -> Option<(&str, &str)> {
    let find = |what: &str| {
        let mut columns = table.columns.iter();
        let column = columns.find(|c| matches!(&c.generated, Generated::Stored(e) if e == what));
        column.map(|column| column.name.as_str())
    };
    find("ROW START").zip(find("ROW END"))
}

/// Everything with a schema that a query names, as far as the server wrote it:
/// it quotes all names then, and gives each its schema.
pub(super) fn references(query: &str) -> Vec<ObjectRef> {
    let tokens: Vec<_> = tokens(query, &RULES).collect();
    let text = |ix: usize| {
        tokens
            .get(ix)
            .map_or("", |token| &query[token.range.clone()])
    };
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for ix in 0..tokens.len() {
        let is_name = |ix: usize| {
            let token = tokens.get(ix);
            token.is_some_and(|token| token.kind == TokenKind::QuotedIdentifier)
        };
        let starts = ix == 0 || text(ix - 1) != ".";
        if !starts || !is_name(ix) || text(ix + 1) != "." || !is_name(ix + 2) {
            continue;
        }
        let kind = match text(ix + 3) {
            "(" => ObjectKind::Routine(RoutineKind::Function),
            _ => ObjectKind::Relation(RelationKind::Table),
        };
        let name = ObjectName::new(bare(text(ix)), bare(text(ix + 2)));
        let object = ObjectRef::new(kind, name);
        if seen.insert(object.clone()) {
            found.push(object);
        }
    }
    found
}

/// The query of a view in this schema, with the schema in front of its
/// functions. MySQL leaves it out there, and only there.
pub(super) fn qualified_calls(query: &str, schema: &str) -> String {
    let tokens = tokens(query, &RULES).filter(|token| token.kind != TokenKind::Comment);
    let tokens: Vec<_> = tokens.collect();
    let text = |ix: usize| {
        tokens
            .get(ix)
            .map_or("", |token| &query[token.range.clone()])
    };
    let mut complete = String::with_capacity(query.len());
    let mut copied = 0;
    let mut depth = 0;
    // How deep the lists of `with` are that are being read.
    let mut lists = Vec::new();
    for (ix, token) in tokens.iter().enumerate() {
        match text(ix).to_ascii_lowercase().as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            "with" if !text(ix + 1).eq_ignore_ascii_case("rollup") => lists.push(depth),
            "select" if lists.last() == Some(&depth) => {
                lists.pop();
            }
            _ => {}
        }
        // An alias can have a list of columns as well: `(select …) `x` (`a`)`.
        let is_call = token.kind == TokenKind::QuotedIdentifier
            && text(ix + 1) == "("
            && ix > 0
            && !matches!(text(ix - 1), "." | ")")
            && lists.last() != Some(&depth);
        if is_call {
            let start = token.range.start;
            complete.push_str(&query[copied..start]);
            complete.push_str(&quoted(schema));
            complete.push('.');
            copied = start;
        }
    }
    complete.push_str(&query[copied..]);
    complete
}

/// The names of the columns of a query that the server wrote, where each has
/// an alias.
fn result_names(query: &str) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let (mut depth, mut inside) = (0, false);
    let mut alias = None;
    let mut before = "";
    for token in tokens(query, &RULES).filter(|token| token.kind != TokenKind::Comment) {
        let text = &query[token.range.clone()];
        let word = text.to_ascii_lowercase();
        match word.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            "select" if depth == 0 && !inside => inside = true,
            "," | "from" | "union" | "limit" if depth == 0 && inside => {
                names.push(alias.take()?);
                if word != "," {
                    return Some(names);
                }
            }
            _ if inside && depth == 0 => {
                let is_alias = before == "as" && token.kind == TokenKind::QuotedIdentifier;
                alias = is_alias.then(|| bare(text));
            }
            _ => {}
        }
        before = match word.as_str() {
            "as" => "as",
            _ => "",
        };
    }
    names.push(alias?);
    Some(names)
}

/// A name without its backticks.
fn bare(name: &str) -> String {
    let inner = name.strip_prefix('`').and_then(|n| n.strip_suffix('`'));
    inner.unwrap_or(name).replace("``", "`")
}

fn quoted(name: &str) -> String {
    MySqlDialect.quote_identifier(name)
}

fn literal(text: &str) -> String {
    MySqlDialect.quote_literal(text)
}

fn qualified(name: &ObjectName) -> String {
    MySqlDialect.qualified_name(&name.schema, &name.name)
}

/// Roles of MariaDB have no host.
fn is_user(name: &str) -> bool {
    name.contains('@')
}

/// `` `root`@`%` `` for `root@%`.
pub(super) fn account(name: &str) -> String {
    match name.rsplit_once('@') {
        Some((user, host)) => format!("{}@{}", quoted(user), quoted(host)),
        None => quoted(name),
    }
}

/// `` DEFINER=`root`@`%` `` with a space behind it, or nothing.
pub(super) fn definer(name: &str) -> String {
    match name.is_empty() {
        true => String::new(),
        false => format!("DEFINER={} ", account(name)),
    }
}

/// The definer that a `CREATE` or `ALTER` statement names, as it stands there.
fn definer_in(sql: &str) -> Option<&str> {
    let (head, rest) = sql.split_once("DEFINER=")?;
    // Anything else is inside of the definition.
    let is_head = |c: char| c.is_ascii_alphabetic() || matches!(c, ' ' | '=' | '_');
    let is_named = ["CREATE ", "ALTER "]
        .iter()
        .any(|word| head.starts_with(word));
    let is_named = is_named && head.chars().all(is_head);
    let end = is_named.then(|| account_end(rest))?;
    (end > 0).then(|| &rest[..end])
}

/// Where a user ends, mostly with `@` and a host.
fn account_end(rest: &str) -> usize {
    let ends = tokens(rest, &RULES)
        .take_while(|token| {
            let text = &rest[token.range.clone()];
            text == "@" || token.kind == TokenKind::QuotedIdentifier
        })
        .map(|token| token.range.end);
    ends.last().unwrap_or_default()
}

/// `CREATE FUNCTION …` for `CREATE DEFINER=… FUNCTION …`.
fn without_definer(sql: &str) -> String {
    let Some(rest) = sql.strip_prefix("CREATE DEFINER=") else {
        return sql.to_owned();
    };
    format!("CREATE {}", rest[account_end(rest)..].trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_written_and_read() {
        for (schema, name) in [
            ("s", "t"),
            ("a.b", "c`d"),
            ("", "x y"),
            ("`", "``"),
            ("ü", "1"),
        ] {
            let name = ObjectName::new(schema, name);
            assert_eq!(MYSQL.read_name(&MYSQL.name(&name)), Some(name));
        }
        assert_eq!(MYSQL.name(&ObjectName::new("s", "a`b")), "`s`.`a``b`");
        let read = |sql: &str| MYSQL.read_name(sql);
        assert_eq!(
            read("shop . `order`"),
            Some(ObjectName::new("shop", "order"))
        );
        for wrong in ["", "a.", "a.b.c", "a b", "'a'", "`a", "a; drop table b"] {
            assert_eq!(read(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn tables_never_get_the_mode_of_a_routine() {
        let mode = vec![(MODE.to_owned(), String::new())];
        let step = |sql: &str| Step {
            object: ObjectRef::schema("s"),
            sql: sql.into(),
        };
        let steps = vec![
            (step("CREATE FUNCTION f"), mode.clone()),
            (step("ALTER TABLE a"), Settings::new()),
            (step("ALTER TABLE b"), Settings::new()),
            (step("CREATE FUNCTION g"), mode),
        ];
        let make = |object, sql| Step { object, sql };
        let steps = with_settings(steps, |step| &step.object, |step| &step.sql, make);
        let sql: Vec<_> = steps.iter().map(|step| step.sql.as_str()).collect();
        let expected = [
            "SET @old_sql_mode = @@sql_mode",
            "SET sql_mode = ''",
            "CREATE FUNCTION f",
            "SET sql_mode = @old_sql_mode",
            "ALTER TABLE a",
            "ALTER TABLE b",
            "SET sql_mode = ''",
            "CREATE FUNCTION g",
            "SET sql_mode = @old_sql_mode",
        ];
        assert_eq!(sql, expected);
    }

    #[test]
    fn definers_are_split_at_the_last_sign() {
        assert_eq!(definer("a@b@%"), "DEFINER=`a@b`@`%` ");
        assert_eq!(definer("admins"), "DEFINER=`admins` ");
        assert_eq!(definer(""), "");
        for definer in ["`a@b`@`%`", "`x y`"] {
            let sql = format!("CREATE DEFINER={definer} TRIGGER `t` BEFORE");
            assert_eq!(without_definer(&sql), "CREATE TRIGGER `t` BEFORE");
        }
    }

    #[test]
    fn finds_what_a_view_needs() {
        let sql = "select `v`.`id` AS `id`,`s`.`f`(`v`.`a`) AS `b` from (`s`.`t``x` `v` \
                   join `other`.`t` on((`other`.`t`.`id` = 'a `b`.`c`')))";
        let found = references(sql);
        let has = |schema: &str, name: &str, is_function: bool| {
            found.iter().any(|object| {
                object.name == ObjectName::new(schema, name)
                    && matches!(object.kind, ObjectKind::Routine(_)) == is_function
            })
        };
        assert!(has("s", "f", true) && has("s", "t`x", false) && has("other", "t", false));
        assert!(!has("t", "id", false) && !has("b", "c", false));
    }

    #[test]
    fn calls_get_a_schema() {
        for (sql, expected) in [
            (
                "select 1 group by 1 with rollup having `f`(1)",
                "select 1 group by 1 with rollup having `s`.`f`(1)",
            ),
            (
                "select `f`(`t`.`a`,`g`()) AS `b`",
                "select `s`.`f`(`t`.`a`,`s`.`g`()) AS `b`",
            ),
            (
                "select `s`.`f`(1),concat('`f`(')",
                "select `s`.`f`(1),concat('`f`(')",
            ),
            (
                "with `x` (`a`) as (select `f`(1)),`y` (`b`) as (select 1) select `f`(`a`) from `x`",
                "with `x` (`a`) as (select `s`.`f`(1)),`y` (`b`) as (select 1) \
                 select `s`.`f`(`a`) from `x`",
            ),
            (
                "select 1 from (select 1) `x` (`a`)",
                "select 1 from (select 1) `x` (`a`)",
            ),
        ] {
            assert_eq!(qualified_calls(sql, "s"), expected);
        }
    }

    #[test]
    fn finds_the_columns_of_a_query() {
        let names = |sql: &str| result_names(sql).map(|names| names.join("|"));
        let found = names("select `t`.`a` AS `a`,if(1,2,(select 1 AS `x`)) AS `b,c` from `t`");
        assert_eq!(found.as_deref(), Some("a|b,c"));
        assert_eq!(names("select 1 AS `1`").as_deref(), Some("1"));
        let with = "with `x` as (select 1 AS `n`) select `x`.`n` AS `m` from `x`";
        assert_eq!(names(with).as_deref(), Some("m"));
        assert_eq!(
            names("select 1 AS `a` union select 2 AS `b`").as_deref(),
            Some("a")
        );
        assert_eq!(names("select `a` from `t`"), None);
    }

    #[test]
    fn zero_dates() {
        for (default, is) in [
            ("'0000-00-00'", true),
            ("'2020-01-00 00:00:00'", true),
            ("'2020-01-01'", false),
            ("'a'", false),
            ("'ääää-00-'", false),
            ("current_timestamp()", false),
        ] {
            assert_eq!(has_zero_date(default), is, "{default}");
        }
    }
}
