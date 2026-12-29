//! Dialogs for the name, schema, owner, and comment of an object.

use gpui_kit::{App, Window};
use otterbase_core::{
    catalog::*,
    ddl::{Action, Changed, Plan},
};
use uuid::Uuid;

use super::{Place, read, schemas_of, some};
use crate::{
    features::{
        design::{
            dialog::{Ask, ask},
            form::Field,
            known,
        },
        object::full_name,
    },
    state::notices,
};

struct About {
    place: Place,
    object: ObjectRef,
    name: String,
    schema: String,
    owner: String,
    comment: String,
}

fn about_fields(about: &About) -> Vec<Field<About>> {
    let kind = about.object.kind;
    let mut fields = vec![Field::text(
        "name",
        "Name",
        |about: &About| about.name.clone(),
        |about, text| about.name = text,
    )];
    if !about.place.ddl.can_rename(kind) {
        fields.clear();
    }
    if kind.is_in_schema() && !kind.is_part() && about.place.has.schemas {
        fields.push(Field::choice(
            "schema",
            "Schema",
            |about: &About| schemas_of(&about.place.known, &about.schema),
            |about| about.schema.clone(),
            |about, text| about.schema = text,
        ));
    }
    if !kind.is_part() && about.place.has.owners {
        fields.push(
            Field::text(
                "owner",
                "Owner",
                |about: &About| about.owner.clone(),
                |about, text| about.owner = text,
            )
            .suggest(|about| known::roles(&about.place.known)),
        );
    }
    if about.place.ddl.has_comment(kind) {
        fields.push(Field::text(
            "comment",
            "Comment",
            |about: &About| about.comment.clone(),
            |about, text| about.comment = text,
        ));
    }
    fields
}

/// Whether [`describe`] works for it.
pub fn can_describe(kind: ObjectKind) -> bool {
    kind.is_in_schema() || matches!(kind, ObjectKind::Schema | ObjectKind::Database)
}

fn described(catalog: &Catalog, object: &ObjectRef) -> Option<(String, Option<String>)> {
    let name = &object.name.name;
    let schema = catalog.schema(&object.name.schema)?;
    let part = object.detail.as_deref().unwrap_or_default();
    let table = || schema.relation(name);
    let found = match object.kind {
        ObjectKind::Schema => (schema.owner.clone(), schema.comment.clone()),
        ObjectKind::Relation(_) => {
            let relation = table()?;
            (relation.owner.clone(), relation.comment.clone())
        }
        ObjectKind::Routine(_) => {
            let routine = schema.routine(object.kind, name, part)?;
            (routine.owner.clone(), routine.comment.clone())
        }
        ObjectKind::Sequence => {
            let sequence = schema.sequence(name)?;
            (sequence.owner.clone(), sequence.comment.clone())
        }
        ObjectKind::Event => {
            let event = schema.event(name)?;
            (event.owner.clone(), event.comment.clone())
        }
        ObjectKind::Type(_) => {
            let found = schema.data_type(name)?;
            (found.owner.clone(), found.comment.clone())
        }
        kind => {
            let table = table()?;
            macro_rules! comment {
                ($list:ident) => {
                    table
                        .$list
                        .iter()
                        .find(|item| item.name == part)?
                        .comment
                        .clone()
                };
            }
            let comment = match kind {
                ObjectKind::Column => comment!(columns),
                ObjectKind::Constraint => comment!(constraints),
                ObjectKind::ForeignKey => comment!(foreign_keys),
                ObjectKind::Index => comment!(indexes),
                ObjectKind::Trigger => comment!(triggers),
                ObjectKind::Policy => comment!(policies),
                ObjectKind::Rule => comment!(rules),
                _ => return None,
            };
            (String::new(), comment)
        }
    };
    Some(found)
}

pub fn describe(
    connection: Uuid,
    object: ObjectRef,
    focus: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    if object.kind == ObjectKind::Database {
        return describe_database(connection, &object.name.name, focus, window, cx);
    }
    read(
        connection,
        object.clone(),
        window,
        cx,
        move |place, baseline, window, cx| {
            let Some((owner, comment)) = described(&baseline.catalog, &object) else {
                return notices::error("Nothing to change", "It isn't there any longer.", cx);
            };
            let about = About {
                place: place.clone(),
                name: object.short_name().to_owned(),
                schema: object.name.schema.clone(),
                owner,
                comment: comment.unwrap_or_default(),
                object: object.clone(),
            };
            let title = format!("The {} {}", object.kind.label(), full_name(&object));
            let from = baseline.catalog.clone();
            let make = move |about: &About| describe_plan(&from, about);
            let dialog = Ask {
                baseline: Some(baseline),
                focus: Some(focus),
                ..place.ask(title, "Save", about, about_fields, make)
            };
            ask(dialog, window, cx);
        },
    );
}

fn describe_plan(from: &Catalog, about: &About) -> Result<Plan, String> {
    let object = &about.object;
    if about.name.trim().is_empty() {
        return Err("It needs a name.".into());
    }
    let gone = || "It isn't there any longer.".to_owned();
    let has_owner = about.place.has.owners && !object.kind.is_part();
    let owner = has_owner.then_some(about.owner.trim());
    let owner = owner.filter(|owner| !owner.is_empty());
    let changed = Changed::describe(from, object, owner, Some(some(&about.comment)));
    let mut changed = changed.ok_or_else(gone)?;
    let name = match object.kind {
        ObjectKind::Schema => ObjectName::new(about.name.as_str(), ""),
        _ => ObjectName::new(about.schema.as_str(), about.name.as_str()),
    };
    let is_same = match object.kind.is_part() {
        true => object.short_name() == about.name,
        false => object.name == name,
    };
    if !is_same {
        let place = &about.place;
        if Changed::is_taken(place.ddl, from, object, &name, place.exact_tables) {
            return Err(format!("“{}” is there already.", about.name));
        }
        let named = Changed::rename(about.place.ddl, &changed.to, object, &name);
        let named = named.ok_or_else(gone)?;
        (changed.to, changed.renames) = (named.to, named.renames);
    }
    about.place.plan(&changed)
}

fn describe_database(
    connection: Uuid,
    name: &str,
    focus: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let server = place.known.server.clone().unwrap_or_default();
    let Some(database) = server.databases.iter().find(|d| d.name == name).cloned() else {
        return;
    };
    let is_current = server.current_database == name;
    let about = About {
        place: place.clone(),
        object: ObjectRef::server(ObjectKind::Database, name),
        name: name.into(),
        schema: String::new(),
        owner: database.owner.clone(),
        comment: database.comment.clone().unwrap_or_default(),
    };
    let title = format!("The database {name}");
    let dialog = place
        .clone()
        .ask(title, "Save", about, about_fields, move |about| {
            let old = database.name.as_str();
            let mut steps = Vec::new();
            if about.name.trim().is_empty() {
                return Err("It needs a name.".into());
            }
            if about.comment.trim() != database.comment.as_deref().unwrap_or_default() {
                let comment = about.comment.trim();
                steps.extend(
                    place
                        .ddl
                        .act(&Action::CommentDatabase { name: old, comment }),
                );
            }
            if about.owner != database.owner {
                let owner = about.owner.trim();
                steps.extend(place.ddl.act(&Action::OwnDatabase { name: old, owner }));
            }
            if about.name != old {
                if is_current {
                    return Err(
                        "This connection uses the database, so it can't be renamed. Do it \
                            from another one."
                            .into(),
                    );
                }
                steps.extend(place.ddl.act(&Action::RenameDatabase {
                    name: old,
                    to: &about.name,
                }));
            }
            Ok(Plan {
                steps,
                delimiter: None,
            })
        });
    ask(
        Ask {
            focus: Some(focus),
            ..dialog
        },
        window,
        cx,
    );
}
