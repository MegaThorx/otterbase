//! The dialog for a sequence.

use std::sync::Arc;

use gpui_kit::{App, Window};
use otterbase_core::{
    catalog::*,
    ddl::{Baseline, Changed, Features},
};
use uuid::Uuid;

use super::{Place, schemas_of, some};
use crate::features::design::{
    dialog::{Ask, ask},
    form::Field,
    known,
};

struct SequenceForm {
    has: Features,
    known: Arc<Catalog>,
    schema: String,
    sequence: Sequence,
}

fn sequence_fields(model: &SequenceForm) -> Vec<Field<SequenceForm>> {
    type Number = fn(&mut Sequence) -> &mut i64;
    let number = |id: &'static str, label: &'static str, of: Number| {
        Field::text(
            id,
            label,
            move |model: &SequenceForm| of(&mut model.sequence.clone()).to_string(),
            move |model, text| {
                if let Ok(number) = text.trim().parse() {
                    *of(&mut model.sequence) = number;
                }
            },
        )
        .mono()
    };
    let mut fields = vec![
        Field::text(
            "name",
            "Name",
            |model: &SequenceForm| model.sequence.name.clone(),
            |model, text| model.sequence.name = text,
        ),
        Field::choice(
            "schema",
            "Schema",
            |model: &SequenceForm| schemas_of(&model.known, &model.schema),
            |model| model.schema.clone(),
            |model, text| model.schema = text,
        ),
        Field::choice(
            "type",
            "Type",
            |model: &SequenceForm| {
                let types = model.has.sequences.iter();
                types.map(|name| ((*name).into(), (*name).into())).collect()
            },
            |model| model.sequence.type_name.clone(),
            |model, text| {
                let sequence = &mut model.sequence;
                let was_full = sequence.max == limit(&sequence.type_name, &model.has);
                sequence.max = match was_full {
                    true => limit(&text, &model.has),
                    false => sequence.max.min(limit(&text, &model.has)),
                };
                sequence.type_name = text;
            },
        ),
        number("increment", "Count by", |sequence| &mut sequence.increment),
        number("start", "Start with", |sequence| &mut sequence.start),
        number("min", "Smallest", |sequence| &mut sequence.min),
        number("max", "Largest", |sequence| &mut sequence.max),
        number("cache", "Keep ready", |sequence| &mut sequence.cache),
        Field::flag(
            "cycles",
            "Start again after the last number",
            |model: &SequenceForm| model.sequence.cycles,
            |model, on| model.sequence.cycles = on,
        ),
        Field::text(
            "owner",
            "Owner",
            |model: &SequenceForm| model.sequence.owner.clone(),
            |model, text| model.sequence.owner = text,
        )
        .placeholder("You")
        .suggest(|model| known::roles(&model.known)),
        Field::text(
            "comment",
            "Comment",
            |model: &SequenceForm| model.sequence.comment.clone().unwrap_or_default(),
            |model, text| model.sequence.comment = some(&text),
        ),
    ];
    if !model.has.owners {
        fields.retain(|field| field.id != "owner");
    }
    fields
}

fn limit(type_name: &str, has: &Features) -> i64 {
    let bits = match type_name {
        "tinyint" => 8,
        "smallint" => 16,
        "mediumint" => 24,
        "integer" | "int" => 32,
        _ => return has.largest_number,
    };
    let full = (1 << (bits - 1)) - 1;
    // MariaDB keeps the last one for itself, whatever the type.
    full - (i64::MAX - has.largest_number)
}

pub(super) fn sequence_dialog(
    place: &Place,
    old: Option<(ObjectName, Baseline)>,
    schema: &str,
    sequence: Sequence,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, ok) = match &old {
        Some((name, _)) => (format!("The sequence {name}"), "Save"),
        None => ("New sequence".into(), "Create"),
    };
    let model = SequenceForm {
        has: place.has,
        known: place.known.clone(),
        schema: schema.to_owned(),
        sequence,
    };
    let (here, name) = (place.clone(), old.as_ref().map(|(name, _)| name.clone()));
    let baseline = old.map(|(_, baseline)| baseline);
    let from = baseline
        .as_ref()
        .map(|b| b.catalog.clone())
        .unwrap_or_default();
    let make = move |model: &SequenceForm| {
        if model.sequence.name.trim().is_empty() {
            return Err("The sequence needs a name.".into());
        }
        let changed = Changed::sequence(
            here.ddl,
            &from,
            name.as_ref(),
            &model.schema,
            model.sequence.clone(),
        );
        here.plan(&changed)
    };
    let dialog = Ask {
        baseline,
        ..place.ask(title, ok, model, sequence_fields, make)
    };
    ask(dialog, window, cx);
}

pub fn new_sequence(connection: Uuid, schema: &str, window: &mut Window, cx: &mut App) {
    if let Some(place) = Place::new(connection, cx) {
        let sequence = Sequence {
            type_name: "bigint".into(),
            start: 1,
            min: 1,
            max: place.has.largest_number,
            increment: 1,
            cache: 1,
            ..Sequence::default()
        };
        sequence_dialog(&place, None, schema, sequence, window, cx);
    }
}
