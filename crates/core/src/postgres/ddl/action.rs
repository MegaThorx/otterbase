use super::{id, ids, qualified};
use crate::{
    Dialect as _,
    catalog::*,
    ddl::{Action, Bound, PlanStep, Warning},
    postgres::PostgresDialect,
};

fn bound(bound: &Bound) -> String {
    match bound {
        Bound::Range { from, to } => format!("FOR VALUES FROM ({from}) TO ({to})"),
        Bound::List(values) => format!("FOR VALUES IN ({values})"),
        Bound::Hash { modulus, remainder } => {
            format!("FOR VALUES WITH (MODULUS {modulus}, REMAINDER {remainder})")
        }
        Bound::Default => "DEFAULT".into(),
    }
}

fn table(name: &ObjectName) -> ObjectRef {
    ObjectRef::new(ObjectKind::Relation(RelationKind::Table), name.clone())
}

pub fn act(action: &Action<'_>) -> Vec<PlanStep> {
    let database = |name: &str| ObjectRef::server(ObjectKind::Database, name);
    let lost = |text: &str| Warning::LosesData(text.into());
    match action {
        Action::Drop { object, cascade } => {
            let sql = super::drop(object) + if *cascade { " CASCADE" } else { "" };
            let mut step = PlanStep::new((*object).clone(), sql);
            if matches!(
                object.kind,
                ObjectKind::Relation(
                    RelationKind::Table
                        | RelationKind::PartitionedTable
                        | RelationKind::MaterializedView
                ) | ObjectKind::Column
            ) {
                step = step.warn(lost("Everything in it is gone."));
            }
            if *cascade {
                step = step.warn(lost("Everything that needs it goes as well."));
            }
            vec![step]
        }
        Action::DropDatabase { name, force } => {
            let force = if *force { " WITH (FORCE)" } else { "" };
            let sql = format!("DROP DATABASE {}{force}", id(name));
            let step = PlanStep::new(database(name), sql).alone();
            vec![
                step.warn(lost("Everything in it is gone."))
                    .warn(Warning::OutsideTransaction),
            ]
        }
        Action::Truncate {
            table: name,
            restart,
            cascade,
        } => {
            let mut sql = format!("TRUNCATE TABLE {}", qualified(name));
            sql += if *restart { " RESTART IDENTITY" } else { "" };
            sql += if *cascade { " CASCADE" } else { "" };
            let mut step = PlanStep::new(table(name), sql).warn(lost("All rows are deleted."));
            if *cascade {
                step = step.warn(lost(
                    "The rows of all tables that refer to it are deleted as well.",
                ));
            }
            vec![step]
        }
        Action::CreateSchema { name, owner } => {
            let mut sql = format!("CREATE SCHEMA {}", id(name));
            if !owner.is_empty() {
                sql += &format!(" AUTHORIZATION {}", id(owner));
            }
            vec![PlanStep::new(ObjectRef::schema(*name), sql)]
        }
        Action::CreateDatabase {
            name,
            owner,
            template,
            encoding,
        } => {
            let mut sql = format!("CREATE DATABASE {}", id(name));
            if !owner.is_empty() {
                sql += &format!(" OWNER {}", id(owner));
            }
            if !template.is_empty() {
                sql += &format!(" TEMPLATE {}", id(template));
            }
            if !encoding.is_empty() {
                let encoding = PostgresDialect.quote_literal(encoding);
                sql += &format!(" ENCODING {encoding}");
            }
            vec![PlanStep::new(database(name), sql).alone()]
        }
        Action::RenameDatabase { name, to } => {
            let sql = format!("ALTER DATABASE {} RENAME TO {}", id(name), id(to));
            vec![PlanStep::new(database(name), sql)]
        }
        Action::OwnDatabase { name, owner } => {
            let sql = format!("ALTER DATABASE {} OWNER TO {}", id(name), id(owner));
            vec![PlanStep::new(database(name), sql)]
        }
        Action::CommentDatabase { name, comment } => {
            let text = match comment.is_empty() {
                true => "NULL".into(),
                false => PostgresDialect.quote_literal(comment),
            };
            let sql = format!("COMMENT ON DATABASE {} IS {text}", id(name));
            vec![PlanStep::new(database(name), sql)]
        }
        Action::CopyTable {
            table,
            relation,
            to,
            rows,
        } => copy(table, relation, to, *rows),
        Action::CreatePartition {
            parent,
            name,
            bound: rows,
            divided,
        } => {
            let mut sql = format!(
                "CREATE TABLE {} PARTITION OF {} {}",
                qualified(name),
                qualified(parent),
                bound(rows)
            );
            if !divided.trim().is_empty() {
                sql += &format!(" PARTITION BY {}", divided.trim());
            }
            let mut step = PlanStep::new(table(name), sql);
            if !matches!(rows, Bound::Default) {
                step = step.warn(Warning::Note(
                    "Fails if the default partition has rows that belong into this one.".into(),
                ));
            }
            vec![step]
        }
        Action::AttachPartition {
            parent,
            name,
            bound: rows,
        } => {
            let sql = format!(
                "ALTER TABLE {} ATTACH PARTITION {} {}",
                qualified(parent),
                qualified(name),
                bound(rows)
            );
            let step = PlanStep::new(table(name), sql);
            vec![step.warn(Warning::Scans).warn(Warning::MayFail(
                "Fails if the table has rows that don't belong into this partition.".into(),
            ))]
        }
        Action::DetachPartition {
            parent,
            name,
            concurrently,
        } => {
            let mut sql = format!(
                "ALTER TABLE {} DETACH PARTITION {}",
                qualified(parent),
                qualified(name)
            );
            sql += if *concurrently { " CONCURRENTLY" } else { "" };
            let step = PlanStep::new(table(name), sql);
            vec![match concurrently {
                true => step.alone().warn(Warning::OutsideTransaction),
                false => step,
            }]
        }
        Action::InstallExtension {
            name,
            schema,
            version,
            cascade,
        } => {
            let mut sql = format!("CREATE EXTENSION {}", id(name));
            if !schema.is_empty() {
                sql += &format!(" SCHEMA {}", id(schema));
            }
            if !version.is_empty() {
                sql += &format!(" VERSION {}", PostgresDialect.quote_literal(version));
            }
            sql += if *cascade { " CASCADE" } else { "" };
            vec![PlanStep::new(
                ObjectRef::server(ObjectKind::Extension, *name),
                sql,
            )]
        }
        Action::UpdateExtension { name, version } => {
            let mut sql = format!("ALTER EXTENSION {} UPDATE", id(name));
            if !version.is_empty() {
                sql += &format!(" TO {}", PostgresDialect.quote_literal(version));
            }
            vec![PlanStep::new(
                ObjectRef::server(ObjectKind::Extension, *name),
                sql,
            )]
        }
        Action::Refresh { view, concurrently } => {
            let word = if *concurrently { " CONCURRENTLY" } else { "" };
            let sql = format!("REFRESH MATERIALIZED VIEW{word} {}", qualified(view));
            let kind = ObjectKind::Relation(RelationKind::MaterializedView);
            let step = PlanStep::new(ObjectRef::new(kind, (*view).clone()), sql);
            vec![match concurrently {
                true => step,
                false => step.warn(Warning::Note(
                    "Nobody can read the view while this runs.".into(),
                )),
            }]
        }
    }
}

fn copy(from: &ObjectName, relation: &Relation, to: &ObjectName, rows: bool) -> Vec<PlanStep> {
    let (source, target) = (qualified(from), qualified(to));
    let step = |sql: String| PlanStep::new(table(to), sql);
    let mut create = step(format!(
        "CREATE TABLE {target} (LIKE {source} INCLUDING ALL)"
    ));
    let shares = |column: &Column| {
        let default = column.default.as_deref().unwrap_or_default();
        default.starts_with("nextval(")
    };
    if relation.columns.iter().any(shares) {
        create = create.warn(Warning::Note(
            "Both tables count with the same sequence.".into(),
        ));
    }
    if !relation.triggers.is_empty() {
        create = create.warn(Warning::Note("Triggers aren't copied.".into()));
    }
    let mut steps = vec![create];
    if let Some(comment) = &relation.comment {
        let text = PostgresDialect.quote_literal(comment);
        steps.push(step(format!("COMMENT ON TABLE {target} IS {text}")));
    }
    if rows {
        let columns = relation.columns.iter().filter(|column| {
            !matches!(
                column.generated,
                Generated::Stored(_) | Generated::Virtual(_)
            )
        });
        let columns = ids(&columns.map(|c| c.name.clone()).collect::<Vec<_>>());
        steps.push(step(match columns.is_empty() {
            true => format!("INSERT INTO {target} SELECT FROM {source}"),
            false => format!(
                "INSERT INTO {target} ({columns}) OVERRIDING SYSTEM VALUE\nSELECT {columns} FROM \
                 {source}"
            ),
        }));
        for column in relation.columns.iter().filter(|column| {
            matches!(
                column.generated,
                Generated::IdentityAlways | Generated::IdentityByDefault
            )
        }) {
            // It goes on after the last number that was copied.
            let name = id(&column.name);
            steps.push(step(format!(
                "SELECT setval(pg_get_serial_sequence({}, {}), max({name})) FROM {target} HAVING \
                 max({name}) > 0",
                PostgresDialect.quote_literal(&target),
                PostgresDialect.quote_literal(&column.name)
            )));
        }
    }
    // Checked faster once all rows are there.
    for key in &relation.foreign_keys {
        steps.push(step(format!("ALTER TABLE {target} ADD {}", key.definition)));
    }
    steps
}
