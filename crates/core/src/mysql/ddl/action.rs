use super::{qualified, quoted};
use crate::{
    catalog::*,
    ddl::{Action, PlanStep, Warning},
};

pub fn act(action: &Action<'_>) -> Vec<PlanStep> {
    let lost = |text: &str| Warning::LosesData(text.into());
    let table =
        |name: &ObjectName| ObjectRef::new(ObjectKind::Relation(RelationKind::Table), name.clone());
    let steps = match action {
        // There is no word for taking everything along that needs it.
        Action::Drop { object, .. } => {
            let step = PlanStep::new((*object).clone(), super::drop(object));
            let holds_rows = matches!(
                object.kind,
                ObjectKind::Relation(RelationKind::Table | RelationKind::PartitionedTable)
                    | ObjectKind::Column
                    | ObjectKind::Schema
            );
            vec![match holds_rows {
                true => step.warn(lost("Everything in it is gone.")),
                false => step,
            }]
        }
        Action::DropDatabase { name, .. } => {
            let object = ObjectRef::schema(*name);
            let sql = super::drop(&object);
            vec![PlanStep::new(object, sql).warn(lost("Everything in it is gone."))]
        }
        Action::Truncate { table: name, .. } => {
            let sql = format!("TRUNCATE TABLE {}", qualified(name));
            vec![PlanStep::new(table(name), sql).warn(lost("All rows are deleted."))]
        }
        Action::CreateSchema { name, .. } => {
            let sql = format!("CREATE DATABASE {}", quoted(name));
            vec![PlanStep::new(ObjectRef::schema(*name), sql)]
        }
        Action::CreateDatabase { name, encoding, .. } => {
            let mut sql = format!("CREATE DATABASE {}", quoted(name));
            if !encoding.is_empty() {
                sql += &format!(" CHARACTER SET {}", quoted(encoding));
            }
            vec![PlanStep::new(ObjectRef::schema(*name), sql)]
        }
        Action::CopyTable {
            table: name,
            relation,
            to,
            rows,
        } => copy(name, relation, to, *rows),
        // The rest is something that neither server has.
        _ => Vec::new(),
    };
    steps.into_iter().map(PlanStep::alone).collect()
}

fn copy(from: &ObjectName, relation: &Relation, to: &ObjectName, rows: bool) -> Vec<PlanStep> {
    let kind = ObjectKind::Relation(RelationKind::Table);
    let object = ObjectRef::new(kind, to.clone());
    let (source, target) = (qualified(from), qualified(to));
    let sql = format!("CREATE TABLE {target} LIKE {source}");
    let mut create = PlanStep::new(object.clone(), sql);
    if !relation.foreign_keys.is_empty() {
        create = create.warn(Warning::Note("Foreign keys aren't copied.".into()));
    }
    if !relation.triggers.is_empty() {
        create = create.warn(Warning::Note("Triggers aren't copied.".into()));
    }
    let mut steps = vec![create];
    if rows {
        let columns = relation.columns.iter();
        let columns = columns.filter(|column| {
            !matches!(
                column.generated,
                Generated::Stored(_) | Generated::Virtual(_)
            )
        });
        let columns: Vec<_> = columns.map(|column| quoted(&column.name)).collect();
        let columns = columns.join(", ");
        let sql = format!("INSERT INTO {target} ({columns})\nSELECT {columns} FROM {source}");
        steps.push(PlanStep::new(object, sql));
    }
    steps
}
