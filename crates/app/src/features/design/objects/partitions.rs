//! Dialogs for copies of tables, and for their partitions.

use std::sync::Arc;

use gpui_kit::{App, Window};
use otterbase_core::{
    catalog::*,
    ddl::{Action, Bound, DdlWriter},
};
use uuid::Uuid;

use super::{Place, read, schemas_of, some};
use crate::{
    features::design::{dialog::ask, form::Field, known},
    state::notices,
};

struct Copy {
    known: Arc<Catalog>,
    schema: String,
    name: String,
    rows: bool,
}

pub fn duplicate(connection: Uuid, table: ObjectName, window: &mut Window, cx: &mut App) {
    let kind = ObjectKind::Relation(RelationKind::Table);
    let object = ObjectRef::new(kind, table.clone());
    read(
        connection,
        object,
        window,
        cx,
        move |place, baseline, window, cx| {
            let Some(relation) = baseline.catalog.relation(&table).cloned() else {
                return notices::error("Nothing to copy", "The table isn't there any longer.", cx);
            };
            let schema = place.known.schema(&table.schema);
            let taken = |name: &str| schema.is_some_and(|schema| schema.relation(name).is_some());
            let names = (1..).map(|number| match number {
                1 => format!("{}_copy", table.name),
                _ => format!("{}_copy_{number}", table.name),
            });
            let mut names = names.skip_while(|name| taken(name));
            let model = Copy {
                known: place.known.clone(),
                schema: table.schema.clone(),
                name: names.next().unwrap_or_default(),
                rows: true,
            };
            let fields = |_: &Copy| {
                vec![
                    Field::text(
                        "name",
                        "Name",
                        |model: &Copy| model.name.clone(),
                        |model, text| model.name = text,
                    ),
                    Field::choice(
                        "schema",
                        "Schema",
                        |model: &Copy| schemas_of(&model.known, &model.schema),
                        |model| model.schema.clone(),
                        |model, text| model.schema = text,
                    ),
                    Field::flag(
                        "rows",
                        "With its rows",
                        |model: &Copy| model.rows,
                        |model, on| model.rows = on,
                    ),
                ]
            };
            let (here, title) = (place.clone(), format!("Duplicate {table}"));
            let make = move |model: &Copy| match model.name.trim().is_empty() {
                true => Err("The copy needs a name.".into()),
                false => here.act(&Action::CopyTable {
                    table: &table,
                    relation: &relation,
                    to: &ObjectName::new(model.schema.as_str(), model.name.as_str()),
                    rows: model.rows,
                }),
            };
            ask(
                place.ask(title, "Duplicate", model, fields, make),
                window,
                cx,
            );
        },
    );
}

struct NewPartition {
    known: Arc<Catalog>,
    ddl: &'static dyn DdlWriter,
    parent: ObjectName,
    /// `RANGE`, `LIST`, or `HASH`.
    strategy: String,
    attach: bool,
    name: String,
    is_default: bool,
    from: String,
    to: String,
    values: String,
    modulus: String,
    remainder: String,
    divided: String,
}

fn partition_fields(model: &NewPartition) -> Vec<Field<NewPartition>> {
    type Text = fn(&mut NewPartition) -> &mut String;
    let text = |id: &'static str, label: &'static str, hint: &'static str, of: Text| {
        Field::text(
            id,
            label,
            move |model: &NewPartition| of(&mut model.copy()).clone(),
            move |model, text| *of(model) = text,
        )
        .placeholder(hint)
    };
    let mut fields = vec![match model.attach {
        true => text("name", "Table", "", |model| &mut model.name)
            .suggest(|model| known::tables(model.ddl, &model.known)),
        false => text("name", "Name", "", |model| &mut model.name),
    }];
    if model.strategy != "HASH" {
        fields.push(Field::flag(
            "default",
            "For all rows that fit nowhere else",
            |model: &NewPartition| model.is_default,
            |model, on| model.is_default = on,
        ));
    }
    match model.strategy.as_str() {
        _ if model.is_default => {}
        "LIST" => fields.push(
            text("values", "Values", "'de', 'at', NULL", |model| {
                &mut model.values
            })
            .mono(),
        ),
        "HASH" => {
            fields.push(text("modulus", "Divided by", "4", |model| {
                &mut model.modulus
            }));
            fields.push(text("remainder", "Remainder", "0", |model| {
                &mut model.remainder
            }));
        }
        _ => {
            fields.push(text("from", "From", "'2025-01-01'", |model| &mut model.from).mono());
            fields.push(
                text("to", "Up to, without", "'2026-01-01'", |model| {
                    &mut model.to
                })
                .mono(),
            );
        }
    }
    if !model.attach {
        fields.push(
            text(
                "divided",
                "Partition by",
                "Not divided any further",
                |model| &mut model.divided,
            )
            .mono(),
        );
    }
    fields
}

impl NewPartition {
    fn copy(&self) -> Self {
        Self {
            known: self.known.clone(),
            ddl: self.ddl,
            parent: self.parent.clone(),
            strategy: self.strategy.clone(),
            attach: self.attach,
            name: self.name.clone(),
            is_default: self.is_default,
            from: self.from.clone(),
            to: self.to.clone(),
            values: self.values.clone(),
            modulus: self.modulus.clone(),
            remainder: self.remainder.clone(),
            divided: self.divided.clone(),
        }
    }

    fn bound(&self) -> Result<Bound, String> {
        let sql = |text: &str, what: &str| some(text).ok_or_else(|| format!("{what} is missing."));
        let number = |text: &str, what: &str| {
            let text = text.trim().parse::<u32>();
            text.map_err(|_| format!("{what} has to be a number."))
        };
        Ok(match self.strategy.as_str() {
            "HASH" => {
                let modulus = number(&self.modulus, "What to divide by")?;
                let remainder = number(&self.remainder, "The remainder")?;
                if remainder >= modulus {
                    return Err("The remainder has to be smaller than what is divided by.".into());
                }
                Bound::Hash { modulus, remainder }
            }
            _ if self.is_default => Bound::Default,
            "LIST" => Bound::List(sql(&self.values, "The list of values")?),
            _ => Bound::Range {
                from: sql(&self.from, "The start")?,
                to: sql(&self.to, "The end")?,
            },
        })
    }
}

/// Makes a partition, or takes in a table that is there as one.
pub fn add_partition(
    connection: Uuid,
    parent: ObjectName,
    attach: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let table = place.known.relation(&parent);
    let key = table.and_then(|table| table.partition_key.clone());
    let strategy = key.unwrap_or_default();
    let strategy = strategy.split([' ', '(']).next().unwrap_or_default();
    let (title, ok) = match attach {
        true => (format!("Attach a table to {parent}"), "Attach"),
        false => (format!("New partition of {parent}"), "Create"),
    };
    let model = NewPartition {
        known: place.known.clone(),
        ddl: place.ddl,
        strategy: strategy.to_uppercase(),
        attach,
        name: String::new(),
        is_default: false,
        from: String::new(),
        to: String::new(),
        values: String::new(),
        modulus: String::new(),
        remainder: String::new(),
        divided: String::new(),
        parent,
    };
    let here = place.clone();
    let make = move |model: &NewPartition| {
        let parent = &model.parent;
        if model.name.trim().is_empty() {
            return Err(match model.attach {
                true => "Choose a table.".into(),
                false => "The partition needs a name.".into(),
            });
        }
        let bound = &model.bound()?;
        if !model.attach {
            return here.act(&Action::CreatePartition {
                parent,
                name: &ObjectName::new(parent.schema.as_str(), model.name.as_str()),
                bound,
                divided: &model.divided,
            });
        }
        let name = here
            .ddl
            .read_name(&model.name)
            .ok_or("This isn't the name of a table.")?;
        let name = match name.schema.is_empty() {
            true => ObjectName::new(parent.schema.as_str(), name.name),
            false => name,
        };
        here.act(&Action::AttachPartition {
            parent,
            name: &name,
            bound,
        })
    };
    ask(
        place.ask(title, ok, model, partition_fields, make),
        window,
        cx,
    );
}

pub fn detach_partition(connection: Uuid, table: ObjectName, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let relation = place.known.relation(&table);
    let Some(partition) = relation.and_then(|table| table.partition_of.clone()) else {
        return;
    };
    struct Detach {
        concurrently: bool,
        can: bool,
    }
    let title = format!("Detach {table} from {}?", partition.parent);
    let fields = |model: &Detach| {
        let note = "The table and its rows stay, on their own.";
        let mut fields = vec![Field::note("note", note)];
        if model.can {
            fields.push(Field::flag(
                "concurrently",
                "Without stopping others",
                |model: &Detach| model.concurrently,
                |model, on| model.concurrently = on,
            ));
        }
        fields
    };
    let model = Detach {
        concurrently: false,
        can: place.major >= 14,
    };
    let here = place.clone();
    let make = move |model: &Detach| {
        here.act(&Action::DetachPartition {
            parent: &partition.parent,
            name: &table,
            concurrently: model.concurrently,
        })
    };
    ask(place.ask(title, "Detach", model, fields, make), window, cx);
}
