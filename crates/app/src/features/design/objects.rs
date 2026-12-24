//! Dialogs about whole objects: what they are called, what they consist of if
//! that is little, and making and dropping them.

use std::{rc::Rc, sync::Arc};

use gpui_kit::{App, SharedString, Window, assets::IconName};
use otterbase_core::{
    catalog::*,
    ddl::{
        Action, Baseline, Bound, ChangeOptions, Changed, DdlWriter, Features, Plan, TypeDesign,
        TypePart,
    },
};
use uuid::Uuid;

use super::{
    dialog::{Ask, ask},
    form::Field,
    known, table,
};
use crate::{
    features::object::full_name,
    state::{State, notices},
};

type Step = Vec<otterbase_core::ddl::PlanStep>;

/// What all of these dialogs need to know.
#[derive(Clone)]
struct Place {
    connection: Uuid,
    ddl: &'static dyn DdlWriter,
    has: Features,
    /// What the app knows of the connection, for suggestions.
    known: Arc<Catalog>,
    major: u32,
    exact_tables: bool,
}

impl Place {
    fn new(connection: Uuid, cx: &App) -> Option<Self> {
        let state = State::global(cx);
        let open = state.connections.read(cx).connection(connection)?;
        let ddl = super::writer(connection, cx)?;
        Some(Self {
            connection,
            ddl,
            has: ddl.features(),
            known: state.catalogs.read(cx).catalog(connection)?,
            major: open.server().major,
            exact_tables: open.server().exact_table_names,
        })
    }

    fn options(&self) -> ChangeOptions {
        ChangeOptions {
            major: self.major,
            ..ChangeOptions::default()
        }
    }

    fn plan(&self, changed: &Changed) -> Result<Plan, String> {
        let plan = changed.plan(self.ddl, &self.options());
        plan.ok_or_else(|| "This database can't do that.".into())
    }

    fn act(&self, action: &Action<'_>) -> Result<Plan, String> {
        let steps: Step = self.ddl.act(action);
        match steps.is_empty() {
            true => Err("This database can't do that.".into()),
            false => Ok(Plan {
                steps,
                delimiter: None,
            }),
        }
    }

    /// A dialog that runs one action and does nothing afterwards.
    fn ask<M: 'static>(
        &self,
        title: impl Into<SharedString>,
        ok: &'static str,
        model: M,
        fields: fn(&M) -> Vec<Field<M>>,
        make: impl Fn(&M) -> Result<Plan, String> + 'static,
    ) -> Ask<M> {
        Ask {
            title: title.into(),
            ok,
            danger: false,
            connection: self.connection,
            model,
            fields,
            make: Rc::new(make),
            baseline: None,
            focus: None,
            done: Rc::new(|_, _, _| {}),
        }
    }
}

fn schemas_of(known: &Catalog, own: &str) -> Vec<(String, SharedString)> {
    let mut names = known::schema_names(known);
    if !names.iter().any(|name| name == own) {
        names.push(own.to_owned().into());
    }
    let names = names.into_iter().map(|name| (name.to_string(), name));
    names.collect()
}

fn some(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Reads an object and all that a change of it can affect.
fn read(
    connection: Uuid,
    object: ObjectRef,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(Place, Baseline, &mut Window, &mut App) + 'static,
) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let what = Introspect::with_dependents(&object);
    let connections = State::global(cx).connections.read(cx);
    let Some(open) = connections.connection(connection) else {
        return;
    };
    let pending = open.introspect(what.clone());
    window
        .spawn(cx, async move |cx| {
            let result = pending.recv().await;
            let _ = cx.update(|window, cx| match result {
                Ok(Ok(catalog)) => {
                    let catalog = Arc::new(catalog);
                    then(place, Baseline { what, catalog }, window, cx);
                }
                Ok(Err(error)) => {
                    let title = format!("“{}” can't be read", object.short_name());
                    notices::error(title, error.message, cx);
                }
                Err(_) => {}
            });
        })
        .detach();
}

// --- Name, schema, owner, and comment ---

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

// --- Dropping and emptying ---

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

// --- Copies and partitions ---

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

// --- Schemas, databases, and extensions ---

struct Named {
    has: Features,
    known: Arc<Catalog>,
    name: String,
    owner: String,
    template: String,
    encoding: String,
}

impl Named {
    fn new(place: &Place) -> Self {
        Self {
            has: place.has,
            known: place.known.clone(),
            name: String::new(),
            owner: String::new(),
            template: String::new(),
            encoding: String::new(),
        }
    }
}

fn named_fields(model: &Named) -> Vec<Field<Named>> {
    let collations = model.has.collations;
    let mut fields = vec![
        Field::text(
            "name",
            "Name",
            |model: &Named| model.name.clone(),
            |model, text| model.name = text,
        ),
        Field::text(
            "owner",
            "Owner",
            |model: &Named| model.owner.clone(),
            |model, text| model.owner = text,
        )
        .placeholder("You")
        .suggest(|model| known::roles(&model.known)),
    ];
    if !model.has.databases {
        fields[1] = Field::text(
            "collation",
            "Collation",
            |model: &Named| model.encoding.clone(),
            |model, text| model.encoding = text,
        )
        .placeholder("As in the server")
        .suggest(move |_| collations.iter().map(|name| (*name).into()).collect());
    }
    fields
}

pub fn new_schema(connection: Uuid, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let here = place.clone();
    let make = move |model: &Named| match model.name.is_empty() {
        true => Err("The schema needs a name.".into()),
        false if !here.has.databases => here.act(&Action::CreateDatabase {
            name: &model.name,
            owner: "",
            template: "",
            encoding: &model.encoding,
        }),
        false => here.act(&Action::CreateSchema {
            name: &model.name,
            owner: &model.owner,
        }),
    };
    let model = Named::new(&place);
    ask(
        place.ask("New schema", "Create", model, named_fields, make),
        window,
        cx,
    );
}

pub fn new_database(connection: Uuid, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let here = place.clone();
    let fields = |model: &Named| {
        let mut fields = named_fields(model);
        fields.push(
            Field::text(
                "template",
                "Copy of",
                |model: &Named| model.template.clone(),
                |model, text| model.template = text,
            )
            .placeholder("template1")
            .suggest(|model| {
                let server = model.known.server.iter();
                let databases = server.flat_map(|server| &server.databases);
                let databases = databases.map(|database| database.name.clone().into());
                databases.chain(["template0".into()]).collect()
            }),
        );
        fields.push(
            Field::text(
                "encoding",
                "Encoding",
                |model: &Named| model.encoding.clone(),
                |model, text| model.encoding = text,
            )
            .placeholder("As in the template")
            .suggest(|_| ["UTF8", "LATIN1", "SQL_ASCII"].map(Into::into).to_vec()),
        );
        fields
    };
    let make = move |model: &Named| match model.name.is_empty() {
        true => Err("The database needs a name.".into()),
        false => here.act(&Action::CreateDatabase {
            name: &model.name,
            owner: &model.owner,
            template: &model.template,
            encoding: &model.encoding,
        }),
    };
    let model = Named::new(&place);
    ask(
        place.ask("New database", "Create", model, fields, make),
        window,
        cx,
    );
}

struct Install {
    known: Arc<Catalog>,
    name: String,
    schema: String,
    version: String,
    cascade: bool,
}

pub fn install_extension(connection: Uuid, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let fields = |model: &Install| {
        let server = model.known.server.as_ref();
        let mut available = server
            .iter()
            .flat_map(|server| &server.available_extensions);
        let found = available.find(|extension| extension.name == model.name);
        let mut fields = vec![
            Field::text(
                "name",
                "Name",
                |model: &Install| model.name.clone(),
                |model, text| model.name = text,
            )
            .suggest(|model| {
                let server = model.known.server.iter();
                let available = server.flat_map(|server| &server.available_extensions);
                available
                    .map(|extension| extension.name.clone().into())
                    .collect()
            }),
        ];
        if let Some(extension) = found {
            let comment = extension.comment.clone().unwrap_or_default();
            fields.push(Field::note(
                "about",
                format!("{comment} ({})", extension.version),
            ));
        }
        fields.extend([
            Field::text(
                "schema",
                "Schema",
                |model: &Install| model.schema.clone(),
                |model, text| model.schema = text,
            )
            .placeholder("The first in the search path")
            .suggest(|model| known::schema_names(&model.known)),
            Field::text(
                "version",
                "Version",
                |model: &Install| model.version.clone(),
                |model, text| model.version = text,
            )
            .placeholder("The newest"),
            Field::flag(
                "cascade",
                "Also install the extensions it needs",
                |model: &Install| model.cascade,
                |model, on| model.cascade = on,
            ),
        ]);
        fields
    };
    let here = place.clone();
    let make = move |model: &Install| match model.name.trim().is_empty() {
        true => Err("Choose an extension.".into()),
        false => here.act(&Action::InstallExtension {
            name: model.name.trim(),
            schema: &model.schema,
            version: &model.version,
            cascade: model.cascade,
        }),
    };
    let model = Install {
        known: place.known.clone(),
        name: String::new(),
        schema: String::new(),
        version: String::new(),
        cascade: false,
    };
    ask(
        place.ask("Install an extension", "Install", model, fields, make),
        window,
        cx,
    );
}

pub fn update_extension(connection: Uuid, name: &str, window: &mut Window, cx: &mut App) {
    let Some(place) = Place::new(connection, cx) else {
        return;
    };
    let server = place.known.server.clone().unwrap_or_default();
    let installed = server.extensions.iter().find(|e| e.name == name);
    let version = installed.map(|e| e.version.clone()).unwrap_or_default();
    let fields = |_: &String| {
        vec![
            Field::text(
                "version",
                "To version",
                |version: &String| version.clone(),
                |version, text| *version = text,
            )
            .placeholder("The newest"),
        ]
    };
    let (here, own) = (place.clone(), name.to_owned());
    let make = move |version: &String| {
        here.act(&Action::UpdateExtension {
            name: &own,
            version,
        })
    };
    let title = format!("Update {name}, now at {version}");
    ask(
        place.ask(title, "Update", String::new(), fields, make),
        window,
        cx,
    );
}

// --- Sequences ---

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

fn sequence_dialog(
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

// --- Types ---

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

fn type_dialog(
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

/// Whether [`edit`] works for it.
pub fn can_edit(kind: ObjectKind) -> bool {
    matches!(
        kind,
        ObjectKind::Sequence
            | ObjectKind::Type(DataTypeKind::Enum | DataTypeKind::Composite | DataTypeKind::Domain)
    )
}

/// Changes a sequence or type.
pub fn edit(connection: Uuid, object: ObjectRef, window: &mut Window, cx: &mut App) {
    read(
        connection,
        object.clone(),
        window,
        cx,
        move |place, baseline, window, cx| {
            let name = object.name.clone();
            let catalog = baseline.catalog.clone();
            let schema = catalog.schema(&name.schema);
            let old = Some((name.clone(), baseline));
            if object.kind == ObjectKind::Sequence
                && let Some(sequence) = schema.and_then(|schema| schema.sequence(&name.name))
            {
                sequence_dialog(&place, old, &name.schema, sequence.clone(), window, cx);
            } else if let Some(found) = schema.and_then(|schema| schema.data_type(&name.name)) {
                type_dialog(&place, old, &name.schema, found.clone(), window, cx);
            } else {
                notices::error("Nothing to change", "It isn't there any longer.", cx);
            }
        },
    );
}

/// Whether the connection can be used for any of this right now.
pub fn is_open(connection: Uuid, cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    connections.connection(connection).is_some() && super::writer(connection, cx).is_some()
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
