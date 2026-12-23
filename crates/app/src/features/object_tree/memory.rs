//! What the tree remembers from one run to the next.

use std::collections::{BTreeSet, HashMap, HashSet};

use gpui_kit::{App, Global};
use otterbase_core::catalog::{ObjectKind, ObjectRef, RelationKind, Schema};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    contents::{group_of, object_id},
    rows::{child_id, connection_id},
};
use crate::state::{State, connections::OtherDatabase, notices};

/// The name of the tree's state in the store.
const NAME: &str = "object_tree";

/// Kept apart from the tree, which may be closed.
#[derive(Default)]
pub struct Memory {
    /// See [`View::toggled`](super::rows::View::toggled).
    pub toggled: HashSet<u64>,
}

impl Global for Memory {}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    toggled: BTreeSet<u64>,
    databases: HashMap<Uuid, (Uuid, String)>,
}

/// Brings back what the last run left. Reading waits for the disk, so the
/// tree is told once it is there.
pub fn load(cx: &mut App) {
    // Whatever changed last may not have been written yet.
    App::on_app_quit(cx, |cx| {
        save(cx);
        async {}
    })
    .detach();
    let state = State::global(cx);
    let stored = state.store.layouts().get(NAME);
    let connections = state.connections.downgrade();
    cx.spawn(async move |cx| {
        let stored = stored.recv().await.ok().flatten();
        let stored = stored.and_then(|value| serde_json::from_value::<Stored>(value).ok());
        let Some(stored) = stored else {
            return;
        };
        // It fails if the app has quit by now, which is fine.
        let _ = connections.update(cx, |connections, cx| {
            for (id, (parent, name)) in stored.databases {
                connections.restore_database(id, OtherDatabase { parent, name }, cx);
            }
            // Whatever was expanded in the meantime stays as it is.
            let memory = cx.global_mut::<Memory>();
            memory.toggled.extend(stored.toggled);
        });
    })
    .detach();
}

pub fn save(cx: &mut App) {
    let state = State::global(cx);
    let databases = state.connections.read(cx).other_databases().iter();
    let stored = Stored {
        toggled: cx.global::<Memory>().toggled.iter().copied().collect(),
        databases: databases
            .map(|(id, database)| (*id, (database.parent, database.name.clone())))
            .collect(),
    };
    if let Ok(value) = serde_json::to_value(stored) {
        notices::report(state.store.layouts().set(NAME, value), cx);
    }
}

impl Memory {
    pub fn set_expanded(&mut self, id: u64, at_first: bool, expanded: bool) {
        match expanded == at_first {
            true => self.toggled.remove(&id),
            false => self.toggled.insert(id),
        };
    }
}

/// The rows on the way to an object, each with whether it is open at first,
/// and then the row of the object. `schema` is the one that the object is in,
/// if it has been read. A database other than the connection's own stands
/// below the connection `base`.
pub fn path(
    base: Uuid,
    connection: Uuid,
    object: &ObjectRef,
    schema: Option<&Schema>,
) -> (Vec<(u64, bool)>, u64) {
    let mut path = Path::default();
    if base != connection {
        path.enter(connection_id(base), false);
        path.group("Databases", false);
    }
    path.enter(connection_id(connection), false);
    if object.kind != ObjectKind::Schema && !object.kind.is_in_schema() {
        path.group_of(object.kind);
        let row = object_id(path.last(), &object.name.name, None);
        return (path.0, row);
    }
    let row = child_id(path.last(), "schema", &object.name.schema);
    if object.kind == ObjectKind::Schema {
        return (path.0, row);
    }
    path.enter(row, false);
    let row = if object.kind.is_part() || matches!(object.kind, ObjectKind::Relation(_)) {
        relation(&mut path, object, schema)
    } else {
        path.group_of(object.kind);
        let is_routine = matches!(object.kind, ObjectKind::Routine(_));
        let signature = object.detail.as_deref().filter(|_| is_routine);
        object_id(path.last(), &object.name.name, signature)
    };
    match &object.detail {
        Some(part) if object.kind.is_part() => {
            path.enter(row, false);
            path.group_of(object.kind);
            let row = object_id(path.last(), part, None);
            (path.0, row)
        }
        _ => (path.0, row),
    }
}

/// A partition stands under its table, which can be a partition as well.
fn relation(path: &mut Path, object: &ObjectRef, schema: Option<&Schema>) -> u64 {
    let mut chain: Vec<&str> = vec![&object.name.name];
    let mut kind = match object.kind {
        ObjectKind::Relation(kind) => kind,
        _ => RelationKind::Table,
    };
    if let Some(schema) = schema {
        while let Some(relation) = schema.relation(chain[chain.len() - 1]) {
            kind = relation.kind;
            match &relation.partition_of {
                Some(partition) if partition.parent.schema == schema.name => {
                    chain.push(&partition.parent.name);
                }
                _ => break,
            }
        }
    }
    path.group_of(ObjectKind::Relation(kind));
    let mut names = chain.into_iter().rev();
    let mut row = object_id(path.last(), names.next().unwrap_or_default(), None);
    for partition in names {
        path.enter(row, false);
        path.group("Partitions", false);
        row = object_id(path.last(), partition, None);
    }
    row
}

#[derive(Default)]
struct Path(Vec<(u64, bool)>);

impl Path {
    fn last(&self) -> u64 {
        self.0.last().map_or(0, |(id, _)| *id)
    }

    fn enter(&mut self, id: u64, at_first: bool) {
        self.0.push((id, at_first));
    }

    fn group(&mut self, title: &str, at_first: bool) {
        self.enter(child_id(self.last(), "group", title), at_first);
    }

    fn group_of(&mut self, kind: ObjectKind) {
        if let Some((title, open)) = group_of(kind) {
            self.group(title, open);
        }
    }
}
