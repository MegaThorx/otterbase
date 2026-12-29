//! The dialog for an enum, composite type, or domain.

use gpui_kit::{App, Window, assets::IconName};
use otterbase_core::{
    catalog::*,
    ddl::{Baseline, Changed, TypeDesign, TypePart},
};
use uuid::Uuid;

use super::{Place, schemas_of, some};
use crate::features::design::{
    dialog::{Ask, ask},
    form::Field,
    known, table,
};

struct TypeForm {
    place: Place,
    schema: String,
    design: TypeDesign,
}

fn type_fields(model: &TypeForm) -> Vec<Field<TypeForm>> {
    let kind = model.design.data_type.kind;
    let mut fields = vec![
        Field::text(
            "name",
            "Name",
            |model: &TypeForm| model.design.data_type.name.clone(),
            |model, text| model.design.data_type.name = text,
        ),
        Field::choice(
            "schema",
            "Schema",
            |model: &TypeForm| schemas_of(&model.place.known, &model.schema),
            |model| model.schema.clone(),
            |model, text| model.schema = text,
        ),
    ];
    match kind {
        DataTypeKind::Domain => fields.extend(domain_fields(model)),
        _ => fields.extend(part_fields(model)),
    }
    fields.extend([
        Field::text(
            "owner",
            "Owner",
            |model: &TypeForm| model.design.data_type.owner.clone(),
            |model, text| model.design.data_type.owner = text,
        )
        .placeholder("You")
        .suggest(|model| known::roles(&model.place.known)),
        Field::text(
            "comment",
            "Comment",
            |model: &TypeForm| model.design.data_type.comment.clone().unwrap_or_default(),
            |model, text| model.design.data_type.comment = some(&text),
        ),
    ]);
    fields
}

/// The values of an enum, or the fields of a composite type.
fn part_fields(model: &TypeForm) -> Vec<Field<TypeForm>> {
    let is_enum = model.design.data_type.kind == DataTypeKind::Enum;
    let count = model.design.parts.len();
    let mut fields = Vec::new();
    for ix in 0..count {
        let label = match (is_enum, ix) {
            (true, 0) => "Values",
            (false, 0) => "Fields",
            _ => "",
        };
        let name = Field::text(
            format!("part {ix}"),
            label,
            move |model: &TypeForm| {
                let part = model.design.parts.get(ix);
                part.map(|part| part.name.clone()).unwrap_or_default()
            },
            move |model, text| {
                if let Some(part) = model.design.parts.get_mut(ix) {
                    part.name = text;
                }
            },
        );
        let last = match is_enum {
            true => name,
            false => {
                fields.push(name);
                Field::text(
                    format!("part type {ix}"),
                    "Type",
                    move |model: &TypeForm| {
                        let part = model.design.parts.get(ix);
                        part.map(|part| part.field.type_name.clone())
                            .unwrap_or_default()
                    },
                    move |model, text| {
                        if let Some(part) = model.design.parts.get_mut(ix) {
                            part.field.type_name = text;
                        }
                    },
                )
                .placeholder("Type")
                .suggest(|model| known::types(model.place.ddl, &model.place.known))
                .mono()
                .beside()
            }
        };
        let last = match is_enum && ix > 0 {
            true => last.action(IconName::ArrowUp, "Move up", move |model| {
                model.design.parts.swap(ix - 1, ix);
            }),
            false => last,
        };
        fields.push(last.action(IconName::X, "Remove", move |model| {
            if ix < model.design.parts.len() {
                model.design.parts.remove(ix);
            }
        }));
    }
    let label = if is_enum {
        "Add a value"
    } else {
        "Add a field"
    };
    fields.push(Field::button(
        "add",
        label,
        IconName::Plus,
        |model: &mut TypeForm| {
            model.design.parts.push(TypePart::default());
        },
    ));
    fields
}

fn domain_fields(model: &TypeForm) -> Vec<Field<TypeForm>> {
    type Text = fn(&mut Domain) -> &mut Option<String>;
    let of = |model: &TypeForm| model.design.data_type.domain.clone().unwrap_or_default();
    let text = move |id: &'static str, label: &'static str, field: Text| {
        Field::text(
            id,
            label,
            move |model: &TypeForm| field(&mut of(model)).clone().unwrap_or_default(),
            move |model, text| {
                let domain = model.design.data_type.domain.get_or_insert_default();
                *field(domain) = some(&text);
            },
        )
        .mono()
    };
    let mut fields = vec![
        Field::text(
            "base",
            "Based on",
            move |model: &TypeForm| of(model).base_type,
            |model, text| {
                model
                    .design
                    .data_type
                    .domain
                    .get_or_insert_default()
                    .base_type = text;
            },
        )
        .suggest(|model| known::types(model.place.ddl, &model.place.known))
        .mono(),
        Field::flag(
            "not null",
            "Not null",
            move |model: &TypeForm| !of(model).nullable,
            |model, on| {
                model
                    .design
                    .data_type
                    .domain
                    .get_or_insert_default()
                    .nullable = !on
            },
        ),
        text("default", "Default", |domain| &mut domain.default),
        text("collation", "Collation", |domain| &mut domain.collation),
    ];
    for ix in 0..of(model).checks.len() {
        let name = Field::text(
            format!("check {ix}"),
            if ix == 0 { "Checks" } else { "" },
            move |model: &TypeForm| {
                let checks = of(model).checks;
                checks
                    .get(ix)
                    .map(|(name, _)| name.clone())
                    .unwrap_or_default()
            },
            move |model, text| {
                let domain = model.design.data_type.domain.get_or_insert_default();
                if let Some((name, _)) = domain.checks.get_mut(ix) {
                    *name = text;
                }
            },
        )
        .placeholder("Name");
        let condition = Field::text(
            format!("condition {ix}"),
            "Condition",
            move |model: &TypeForm| {
                let checks = of(model).checks;
                checks
                    .get(ix)
                    .map(|(_, sql)| shown_check(sql).to_owned())
                    .unwrap_or_default()
            },
            move |model, text| {
                let domain = model.design.data_type.domain.get_or_insert_default();
                if let Some((_, sql)) = domain.checks.get_mut(ix) {
                    *sql = written_check(text);
                }
            },
        )
        .placeholder("VALUE > 0")
        .mono()
        .beside()
        .action(IconName::X, "Remove", move |model| {
            let domain = model.design.data_type.domain.get_or_insert_default();
            if ix < domain.checks.len() {
                domain.checks.remove(ix);
            }
        });
        fields.extend([name, condition]);
    }
    fields.push(Field::button(
        "add",
        "Add a check",
        IconName::Plus,
        |model: &mut TypeForm| {
            let domain = model.design.data_type.domain.get_or_insert_default();
            let number = domain.checks.len() + 1;
            let name = match number {
                1 => "valid".to_owned(),
                _ => format!("valid_{number}"),
            };
            domain
                .checks
                .push((name, "CHECK (VALUE IS NOT NULL)".into()));
        },
    ));
    fields
}

pub(super) fn type_dialog(
    place: &Place,
    old: Option<(ObjectName, Baseline)>,
    schema: &str,
    data_type: DataType,
    window: &mut Window,
    cx: &mut App,
) {
    let kind = ObjectKind::Type(data_type.kind).label();
    let (title, ok) = match &old {
        Some((name, _)) => (format!("The {kind} {name}"), "Save"),
        None => (format!("New {kind}"), "Create"),
    };
    let mut design = TypeDesign::new(data_type);
    if old.is_none() && design.data_type.kind != DataTypeKind::Domain {
        design.parts.push(TypePart::default());
    }
    let model = TypeForm {
        place: place.clone(),
        schema: schema.to_owned(),
        design,
    };
    let name = old.as_ref().map(|(name, _)| name.clone());
    let baseline = old.map(|(_, baseline)| baseline);
    let from = baseline
        .as_ref()
        .map(|b| b.catalog.clone())
        .unwrap_or_default();
    let make = move |model: &TypeForm| {
        if let Some(problem) = model.design.problem() {
            return Err(problem);
        }
        let (ddl, schema) = (model.place.ddl, &model.schema);
        let changed = Changed::data_type(ddl, &from, name.as_ref(), schema, &model.design);
        model.place.plan(&changed)
    };
    let dialog = Ask {
        baseline,
        ..place.ask(title, ok, model, type_fields, make)
    };
    ask(dialog, window, cx);
}

pub fn new_type(
    connection: Uuid,
    schema: &str,
    kind: DataTypeKind,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(place) = Place::new(connection, cx) {
        let domain = (kind == DataTypeKind::Domain).then(|| Domain {
            nullable: true,
            ..Domain::default()
        });
        let data_type = DataType {
            kind,
            domain,
            ..DataType::default()
        };
        type_dialog(&place, None, schema, data_type, window, cx);
    }
}

/// Only the condition of a check. While one is still typing, its parentheses
/// may not match yet.
fn shown_check(sql: &str) -> &str {
    let around = || sql.strip_prefix("CHECK (")?.strip_suffix(')');
    table::condition(sql).or_else(around).unwrap_or(sql)
}

/// Some write all of it, although nobody has to.
fn written_check(text: String) -> String {
    let word = text.trim_start().get(..5);
    let is_whole = word.is_some_and(|word| word.eq_ignore_ascii_case("check"))
        && text.trim_start()[5..].trim_start().starts_with('(');
    match is_whole {
        true => text,
        false => format!("CHECK ({text})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_are_shown_as_they_are_typed() {
        let sql = "length(VALUE) > 3 AND (VALUE <> ')')";
        for end in 0..=sql.len() {
            let typed = &sql[..end];
            assert_eq!(shown_check(&written_check(typed.into())), typed);
        }
        assert_eq!(
            written_check("checksum(VALUE) > 0".into()),
            "CHECK (checksum(VALUE) > 0)"
        );
        assert_eq!(written_check("check (a > 0)".into()), "check (a > 0)");
        assert_eq!(shown_check("CHECK ((VALUE > 0))"), "VALUE > 0");
        let unusual = "CHECK ((VALUE > 0)) NOT VALID";
        assert_eq!(written_check(shown_check(unusual).into()), unusual);
    }
}
