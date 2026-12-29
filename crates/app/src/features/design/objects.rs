//! Dialogs about whole objects: what they are called, what they consist of if
//! that is little, and making and dropping them.

mod databases;
mod describe;
mod drop;
mod partitions;
mod sequences;
mod types;

pub use databases::{install_extension, new_database, new_schema, update_extension};
pub use describe::{can_describe, describe};
pub use drop::{can_drop, drop_object, truncate};
pub use partitions::{add_partition, detach_partition, duplicate};
pub use sequences::new_sequence;
pub use types::new_type;

use std::{rc::Rc, sync::Arc};

use gpui_kit::{App, SharedString, Window};
use otterbase_core::{
    catalog::*,
    ddl::{Action, Baseline, ChangeOptions, Changed, DdlWriter, Features, Plan},
};
use uuid::Uuid;

use super::{dialog::Ask, form::Field, known};
use crate::state::{State, notices};
use sequences::sequence_dialog;
use types::type_dialog;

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
