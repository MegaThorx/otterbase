//! DDL for SQLite, which keeps the text that created each thing. Whatever
//! isn't changed stays word for word as somebody wrote it.

mod alter;
mod objects;
mod rename;
mod scratch;
pub(super) mod text;

use super::{
    definition::{IndexText, created, index_keys},
    dialect::{RULES, SqliteDialect, unquoted},
    introspect::{STRICT, WITHOUT_ROWID, quoted_list},
};
use crate::{
    Dialect,
    catalog::*,
    ddl::{
        Action, Change, DdlWriter, Features, Options, Part, Plan, PlanStep, Renames, Script,
        TextChange, TextHeader, Warning,
    },
    dialect::{TokenKind, tokens},
};

/// The usual ones first. Any other word works as well, and decides by what it
/// contains.
const TYPES: [&str; 18] = [
    "integer",
    "text",
    "real",
    "blob",
    "numeric",
    "any",
    "varchar(255)",
    "decimal(10,2)",
    "boolean",
    "date",
    "datetime",
    "timestamp",
    "time",
    "json",
    "bigint",
    "double",
    "uuid",
    "int",
];

const FEATURES: Features = Features {
    exact_names: false,
    databases: false,
    owners: false,
    cascade: false,
    materialized_views: false,
    trigger_functions: false,
    rules: false,
    policies: false,
    events: false,
    types: false,
    extensions: false,
    partition_tables: false,
    deferrable: false,
    exclusions: false,
    idle_checks: false,
    unique_constraints: true,
    partial_indexes: true,
    concurrent_indexes: false,
    idle_indexes: false,
    identity: false,
    column_order: true,
    hidden_columns: false,
    nullable_keys: true,
    schemas: false,
    empties_by_delete: true,
    routines: false,
    included_columns: false,
    deferrable_foreign_keys: true,
    unnamed_constraints: true,
    // Another one wouldn't be the rowid.
    key_type: "integer",
    untyped_columns: true,
    table_options: &[
        (
            STRICT,
            "Every value has to fit the type of its column. Without it, a column takes anything.",
        ),
        (
            WITHOUT_ROWID,
            "Rows are found by the primary key alone, which it needs. Smaller and faster for \
             short rows with a key of text or several columns.",
        ),
    ],
    view_columns: false,
    overloads: false,
    shared_key_names: false,
    engines: &[],
    sequences: &[],
    largest_number: i64::MAX,
    defaults: &[
        "NULL",
        "CURRENT_TIMESTAMP",
        "CURRENT_DATE",
        "CURRENT_TIME",
        "0",
        "''",
    ],
    collations: &["NOCASE", "RTRIM", "BINARY"],
};

pub struct SqliteDdl;

impl DdlWriter for SqliteDdl {
    fn create(&self, catalog: &Catalog, object: &ObjectRef, _: Options) -> Option<Script> {
        let schema = catalog.schema(&object.name.schema)?;
        if object.kind == ObjectKind::Schema {
            let only = Catalog {
                schemas: vec![schema.clone()],
                server: None,
            };
            return Some(objects::create_all(&only));
        }
        let relation = schema.relation(&object.name.name)?;
        let mut steps = objects::create(&schema.name, relation);
        if let Some(detail) = &object.detail {
            steps.retain(|step| {
                step.object.kind == object.kind && step.object.detail.as_ref() == Some(detail)
            });
        }
        (!steps.is_empty()).then_some(Script {
            steps,
            delimiter: None,
        })
    }

    fn create_all(&self, catalog: &Catalog, _: Options) -> Script {
        objects::create_all(catalog)
    }

    fn drop(&self, object: &ObjectRef) -> String {
        objects::drop(object)
    }

    fn column(&self, column: &Column) -> String {
        text::column(None, column)
    }

    fn name(&self, name: &ObjectName) -> String {
        objects::name(&name.schema, &name.name)
    }

    fn features(&self) -> Features {
        FEATURES
    }

    fn has_comment(&self, _: ObjectKind) -> bool {
        false
    }

    fn can_rename(&self, kind: ObjectKind) -> bool {
        // A view has to be written anew.
        !matches!(
            kind,
            ObjectKind::Schema | ObjectKind::Relation(RelationKind::View)
        )
    }

    fn can_alter(&self) -> bool {
        true
    }

    fn alter(&self, change: Change<'_>) -> Option<Plan> {
        alter::alter(change)
    }

    fn is_same(&self, now: &Relation, wanted: &Relation) -> Option<bool> {
        Some(alter::is_same(now, wanted))
    }

    fn unseen(&self, now: &Relation, wanted: &Relation) -> Option<&'static str> {
        (alter::conflicts(now) != alter::conflicts(wanted)).then_some(
            "NOT NULL has another ON CONFLICT on the other side. That isn't changed, so it \
             doesn't count.",
        )
    }

    fn is_same_text(&self, a: &str, b: &str) -> bool {
        super::definition::same_sql(a, b)
    }

    fn act(&self, action: &Action<'_>) -> Vec<PlanStep> {
        act(action)
    }

    fn rename(&self, catalog: &Catalog, renames: &Renames) -> Catalog {
        rename::rename(catalog, renames)
    }

    fn text_header(&self, sql: &str) -> Option<TextHeader> {
        objects::text_header(sql)
    }

    fn save_text(&self, change: &TextChange<'_>) -> Option<Result<Plan, String>> {
        Some(save_text(change))
    }

    fn problems(&self, table: &Relation, name_of: &dyn Fn(&str) -> String) -> Vec<String> {
        text::problems(table, name_of)
    }

    fn type_names(&self) -> &'static [&'static str] {
        &TYPES
    }

    fn define(&self, part: Part<'_>) -> String {
        match part {
            Part::ForeignKey(key) => text::foreign_key(key),
            Part::Constraint(constraint) => {
                let word = match constraint.kind {
                    ConstraintKind::PrimaryKey => "PRIMARY KEY",
                    ConstraintKind::Unique => "UNIQUE",
                    _ => return constraint.definition.clone(),
                };
                format!("{word} ({})", quoted_list(&constraint.columns))
            }
            Part::Index(table, index) => objects::index(table, index),
            Part::Policy(..) => String::new(),
        }
    }

    fn canonical_type(&self, name: &str) -> String {
        let words: Vec<_> = name.split_whitespace().collect();
        words.join(" ").to_ascii_uppercase()
    }

    fn read_name(&self, sql: &str) -> Option<ObjectName> {
        let mut parts = Vec::new();
        for (ix, token) in tokens(sql, &RULES).enumerate() {
            let text = &sql[token.range];
            match token.kind {
                TokenKind::Word | TokenKind::QuotedIdentifier if ix % 2 == 0 => {
                    parts.push(unquoted(text));
                }
                _ if ix % 2 == 1 && text == "." => {}
                _ => return None,
            }
        }
        let name = parts.pop()?;
        let schema = parts.pop().unwrap_or_default();
        parts.is_empty().then(|| ObjectName::new(schema, name))
    }

    fn plain_name(&self, expression: &str) -> Option<String> {
        let name = self.read_name(expression)?;
        name.schema.is_empty().then_some(name.name)
    }

    fn index_keys(&self, sql: &str) -> Vec<IndexKey> {
        index_keys(sql)
    }

    fn index_key(&self, key: &IndexKey) -> String {
        objects::index_key(key)
    }
}

fn act(action: &Action<'_>) -> Vec<PlanStep> {
    let table =
        |name: &ObjectName| ObjectRef::new(ObjectKind::Relation(RelationKind::Table), name.clone());
    match action {
        // Those take a new table, see `Changed::without`.
        Action::Drop { object, .. }
            if matches!(
                object.kind,
                ObjectKind::Column | ObjectKind::Constraint | ObjectKind::ForeignKey
            ) =>
        {
            Vec::new()
        }
        Action::Drop { object, .. } => {
            let step = PlanStep::new((*object).clone(), objects::drop(object));
            vec![match object.kind {
                ObjectKind::Relation(RelationKind::Table) => step
                    .warn(Warning::LosesData("Everything in it is gone.".into()))
                    .warn(Warning::LosesData(CASCADES.into())),
                _ => step,
            }]
        }
        Action::Truncate {
            table: name,
            restart,
            ..
        } => {
            let sql = format!("DELETE FROM {}", objects::name(&name.schema, &name.name));
            let delete = PlanStep::new(table(name), sql)
                .warn(Warning::LosesData("All rows are deleted.".into()))
                .warn(Warning::LosesData(CASCADES.into()));
            let mut steps = vec![delete];
            if *restart {
                let sql = format!(
                    "DELETE FROM {} WHERE name = {}",
                    objects::name(&name.schema, "sqlite_sequence"),
                    SqliteDialect.quote_literal(&name.name)
                );
                steps.push(PlanStep::new(table(name), sql));
            }
            steps
        }
        Action::CopyTable {
            table: name,
            relation,
            to,
            rows,
        } => copy(name, relation, to, *rows),
        _ => Vec::new(),
    }
}

const CASCADES: &str = "Rows of other tables that refer to it by a foreign key with ON DELETE \
                        CASCADE are deleted too.";

fn copy(from: &ObjectName, relation: &Relation, to: &ObjectName, rows: bool) -> Vec<PlanStep> {
    let object = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), to.clone());
    let table = Relation {
        foreign_keys: Vec::new(),
        ..relation.clone()
    };
    let (source, target) = (
        objects::name(&from.schema, &from.name),
        objects::name(&to.schema, &to.name),
    );
    let create = objects::create_relation(&target, &table);
    let mut create = PlanStep::new(object.clone(), create);
    if !relation.foreign_keys.is_empty() {
        create = create.warn(Warning::Note("Foreign keys aren't copied.".into()));
    }
    if !relation.triggers.is_empty() {
        create = create.warn(Warning::Note("Triggers aren't copied.".into()));
    }
    let mut steps = vec![create];
    let columns = relation
        .columns
        .iter()
        .filter(|column| !text::is_computed(column));
    let columns: Vec<_> = columns.map(|column| column.name.clone()).collect();
    if rows && !columns.is_empty() {
        let columns = quoted_list(&columns);
        let sql =
            format!("INSERT OR ABORT INTO {target} ({columns})\nSELECT {columns} FROM {source}");
        steps.push(PlanStep::new(object, sql));
    }
    // Two indexes of a file can't share a name.
    for index in relation.indexes.iter().filter(|index| !index.constraint) {
        let name = format!("{}_{}", to.name, index.name);
        let mut sql = index.definition.clone();
        if let Some(text) = IndexText::read(&sql) {
            sql.replace_range(text.table, &SqliteDialect.identifier(&to.name));
        }
        if let Some(created) = created(&sql) {
            sql.replace_range(created.range, &objects::name(&to.schema, &name));
        }
        let object = ObjectRef::new(ObjectKind::Index, to.clone()).with_detail(name);
        steps.push(PlanStep::new(object, sql));
    }
    steps
}

/// Views and triggers can't be replaced, so they are dropped and created again
/// in one transaction.
fn save_text(change: &TextChange<'_>) -> Result<Plan, String> {
    let object = change.object;
    let schema = &object.name.schema;
    let made = created(change.sql).ok_or("This isn't a view or a trigger.")?;
    if made.schema.is_none() && {
        let head = super::definition::HeadText::read(change.sql);
        head.is_some_and(|head| head.temporary)
    } {
        return Err(
            "A temporary view or trigger ends with its session. Create it in a query.".into(),
        );
    }
    let mut steps = Vec::new();
    let mut triggers = Vec::new();
    if let Some((catalog, old)) = change.old {
        let relation = catalog
            .relation(&old.name)
            .ok_or("It isn't there any longer.")?;
        steps.push(PlanStep::new(old.clone(), objects::drop(old)));
        if matches!(old.kind, ObjectKind::Relation(_)) {
            for step in objects::triggers(&old.name.schema, relation) {
                let mut sql = step.sql;
                if object.name.name != old.name.name
                    && let Some(head) = super::definition::HeadText::read(&sql)
                    && let Some(range) = head.table
                {
                    sql.replace_range(range, &SqliteDialect.identifier(&object.name.name));
                }
                triggers.push(PlanStep::new(step.object, sql));
            }
        }
    }
    let sql = match made.schema {
        Some(_) => change.sql.to_owned(),
        None => objects::placed(change.sql, schema),
    };
    steps.push(PlanStep::new(object.clone(), sql));
    steps.extend(triggers);
    Ok(alter::finish(steps, false))
}
