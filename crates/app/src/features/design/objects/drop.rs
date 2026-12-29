//! Dialogs that drop objects and empty tables.

use gpui_kit::{App, Window};
use otterbase_core::{
    catalog::*,
    ddl::{Action, Changed, Features},
};
use uuid::Uuid;

use super::{Place, read};
use crate::{
    features::{
        design::{
            dialog::{Ask, ask},
            form::Field,
        },
        object::full_name,
    },
    state::State,
};

struct Drop {
    object: ObjectRef,
    has: Features,
    needed_by: Vec<ObjectRef>,
    cascade: bool,
    is_current: bool,
}

pub fn can_drop(kind: ObjectKind) -> bool {
    !matches!(
        kind,
        ObjectKind::Role | ObjectKind::ForeignServer | ObjectKind::Publication
    )
}

fn drop_fields(model: &Drop) -> Vec<Field<Drop>> {
    let kind = model.object.kind;
    if kind == ObjectKind::Database {
        return vec![Field::flag(
            "cascade",
            "Also end the sessions of others in it",
            |model: &Drop| model.cascade,
            |model, on| model.cascade = on,
        )];
    }
    let mut fields = Vec::new();
    if !model.needed_by.is_empty() {
        let mut names: Vec<String> = Vec::new();
        for object in model.needed_by.iter().take(12) {
            names.push(format!("{} {}", object.kind.label(), full_name(object)));
        }
        let more = model.needed_by.len().saturating_sub(12);
        if more > 0 {
            names.push(format!("{more} more"));
        }
        let text = format!("These need it: {}.", names.join(", "));
        fields.push(Field::note("needed", text));
    }
    if model.has.cascade
        && !matches!(
            kind,
            ObjectKind::Policy | ObjectKind::Trigger | ObjectKind::Rule
        )
    {
        fields.push(Field::flag(
            "cascade",
            "Also drop everything that needs it",
            |model: &Drop| model.cascade,
            |model, on| model.cascade = on,
        ));
    }
    fields
}

pub fn drop_object(connection: Uuid, object: ObjectRef, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let whole = Action::Drop {
        object: &object,
        cascade: false,
    };
    if object.kind.is_part() && place.ddl.act(&whole).is_empty() {
        return drop_part(connection, object, window, cx);
    }
    let connections = State::global(cx).connections.read(cx);
    let usages = object.kind.has_usages().then(|| {
        let open = connections.connection(connection);
        open.map(|open| open.usages(&object))
    });
    let usages = usages.flatten();
    window
        .spawn(cx, async move |cx| {
            let mut needed_by: Vec<ObjectRef> = Vec::new();
            if let Some(usages) = usages
                && let Ok(Ok(found)) = usages.recv().await
            {
                for usage in found {
                    if usage.evidence == Evidence::Dependency && !needed_by.contains(&usage.object)
                    {
                        needed_by.push(usage.object);
                    }
                }
            }
            let _ = cx.update(|window, cx| {
                let server = place.known.server.as_ref();
                let is_current = object.kind == ObjectKind::Database
                    && server.is_some_and(|server| server.current_database == object.name.name);
                let title = format!("Drop the {} {}?", object.kind.label(), full_name(&object));
                let model = Drop {
                    object,
                    has: place.has,
                    needed_by,
                    cascade: false,
                    is_current,
                };
                let here = place.clone();
                let make = move |model: &Drop| match model.object.kind {
                    ObjectKind::Database if model.is_current => Err(
                        "This connection uses the database, so it can't be dropped. Do it \
                             from another one."
                            .into(),
                    ),
                    ObjectKind::Database => here.act(&Action::DropDatabase {
                        name: &model.object.name.name,
                        force: model.cascade,
                    }),
                    _ => here.act(&Action::Drop {
                        object: &model.object,
                        cascade: model.cascade,
                    }),
                };
                let dialog = Ask {
                    danger: true,
                    ..place.ask(title, "Drop", model, drop_fields, make)
                };
                ask(dialog, window, cx);
            });
        })
        .detach();
}

/// Where it takes more than a statement to drop a part of a table.
fn drop_part(connection: Uuid, object: ObjectRef, window: &mut Window, cx: &mut App) {
    let of = object.clone();
    read(
        connection,
        object,
        window,
        cx,
        move |place, baseline, window, cx| {
            let title = format!("Drop the {} {}?", of.kind.label(), full_name(&of));
            let (here, from) = (place.clone(), baseline.catalog.clone());
            let make = move |(): &()| {
                let changed = Changed::without(here.ddl, &from, &of);
                here.plan(&changed.ok_or("It isn't there any longer.")??)
            };
            let dialog = Ask {
                danger: true,
                baseline: Some(baseline),
                ..place.ask(title, "Drop", (), |()| Vec::new(), make)
            };
            ask(dialog, window, cx);
        },
    );
}

struct Truncate {
    table: ObjectName,
    counts: bool,
    has: Features,
    restart: bool,
    cascade: bool,
}

pub fn truncate(connection: Uuid, table: ObjectName, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let here = place.clone();
    let title = format!("Delete all rows of {table}?");
    let counts = place.known.relation(&table).is_some_and(|table| {
        let mut columns = table.columns.iter();
        columns.any(|column| column.generated == Generated::IdentityByDefault)
    });
    let model = Truncate {
        table,
        counts,
        has: place.has,
        restart: false,
        cascade: false,
    };
    let fields = |model: &Truncate| {
        if model.has.empties_by_delete {
            let mut fields = vec![Field::note("note", "Triggers for deleted rows run.")];
            if model.counts {
                fields.push(Field::flag(
                    "restart",
                    "Start counting from 1 again",
                    |model: &Truncate| model.restart,
                    |model, on| model.restart = on,
                ));
            }
            return fields;
        }
        if !model.has.cascade {
            let text = "Numbers that count up start again. Triggers don't run.";
            return vec![Field::note("note", text)];
        }
        vec![
            Field::flag(
                "restart",
                "Start its sequences again",
                |model: &Truncate| model.restart,
                |model, on| model.restart = on,
            ),
            Field::flag(
                "cascade",
                "Also empty the tables that refer to it",
                |model: &Truncate| model.cascade,
                |model, on| model.cascade = on,
            ),
        ]
    };
    let make = move |model: &Truncate| {
        here.act(&Action::Truncate {
            table: &model.table,
            restart: model.restart,
            cascade: model.cascade,
        })
    };
    let dialog = Ask {
        danger: true,
        ..place.ask(title, "Delete all rows", model, fields, make)
    };
    ask(dialog, window, cx);
}
