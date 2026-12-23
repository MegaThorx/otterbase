//! Turns connections and catalogs into the items of the tree. Only what is
//! expanded gets its children, so a closed schema costs nothing.

use std::collections::{HashMap, HashSet};

use gpui_kit::{App, SharedString, assets::IconName, component::tree::TreeItem};
use otterbase_core::{
    ConnectionColor,
    catalog::{Catalog, ObjectKind, ObjectName, ObjectRef, RelationKind, Schema},
};
use uuid::Uuid;

use super::is_busy;
use crate::{
    registry::TreeNode,
    state::{State, catalogs::Catalogs, connections::ConnectionState},
};

pub type Rows = HashMap<SharedString, Row>;

pub struct Row {
    /// `None` for rows that only say something, such as “Empty”.
    pub node: Option<TreeNode>,
    pub icon: IconName,
    pub busy: bool,
    pub muted: bool,
    pub color: Option<ConnectionColor>,
}

pub fn connection_id(id: Uuid) -> SharedString {
    id.to_string().into()
}

/// Names can hold any character except this one.
pub fn child_id(parent: &str, name: &str) -> SharedString {
    format!("{parent}\0{name}").into()
}

pub fn build(expanded: &HashSet<SharedString>, cx: &App) -> (Vec<TreeItem>, Rows) {
    let state = State::global(cx);
    let (connections, catalogs) = (state.connections.read(cx), state.catalogs.read(cx));
    let mut rows = Rows::new();
    let mut items = Vec::new();
    for profile in connections.profiles() {
        let id = connection_id(profile.id);
        let status = connections.state(profile.id);
        let open = expanded.contains(&id) && !matches!(status, ConnectionState::Failed(_));
        let mut item = TreeItem::new(id.clone(), profile.name.clone())
            .folder(true)
            .expanded(open);
        if open {
            item = match catalogs.catalog(profile.id) {
                Some(catalog) if !catalog.schemas.is_empty() => {
                    let children =
                        schemas(profile.id, &id, &catalog, catalogs, expanded, &mut rows);
                    item.children(children)
                }
                Some(_) => item.child(note(&id, "Reading…", &mut rows)),
                None if is_busy(&status) => item.child(note(&id, "Connecting…", &mut rows)),
                None => item.expanded(false),
            };
        }
        rows.insert(
            id,
            Row {
                node: Some(TreeNode::Connection(profile.id)),
                icon: IconName::Database,
                busy: is_busy(&status),
                muted: status != ConnectionState::Open,
                color: profile.color,
            },
        );
        items.push(item);
    }
    (items, rows)
}

fn schemas(
    connection: Uuid,
    parent: &str,
    catalog: &Catalog,
    catalogs: &Catalogs,
    expanded: &HashSet<SharedString>,
    rows: &mut Rows,
) -> Vec<TreeItem> {
    // The database's own schemas are rarely what someone looks for.
    let own = catalog.schemas.iter().filter(|schema| !schema.system);
    let system = catalog.schemas.iter().filter(|schema| schema.system);
    own.chain(system)
        .map(|schema| {
            let id = child_id(parent, &schema.name);
            let busy = catalogs.is_reading_schema(connection, &schema.name);
            let mut item = TreeItem::new(id.clone(), schema.name.clone()).folder(true);
            if expanded.contains(&id) {
                item = item.expanded(true);
                item = match (schema.loaded, schema.relations.is_empty()) {
                    (true, false) => item.children(relations(connection, &id, schema, rows)),
                    (true, true) => item.child(note(&id, "No tables", rows)),
                    (false, _) if busy => item.child(note(&id, "Reading…", rows)),
                    (false, _) => item.expanded(false),
                };
            }
            let name = ObjectName::new(schema.name.clone(), "");
            rows.insert(
                id,
                Row {
                    node: Some(TreeNode::Object {
                        connection,
                        object: ObjectRef::new(ObjectKind::Schema, name),
                    }),
                    icon: IconName::Layers,
                    busy,
                    muted: schema.system,
                    color: None,
                },
            );
            item
        })
        .collect()
}

fn relations(connection: Uuid, parent: &str, schema: &Schema, rows: &mut Rows) -> Vec<TreeItem> {
    let item = |relation: &otterbase_core::catalog::Relation| {
        let id = child_id(parent, &relation.name);
        let name = ObjectName::new(schema.name.clone(), relation.name.clone());
        let object = ObjectRef::new(ObjectKind::Relation(relation.kind), name);
        let icon = match relation.kind {
            RelationKind::Table | RelationKind::PartitionedTable => IconName::Table2,
            RelationKind::View | RelationKind::MaterializedView => IconName::Eye,
            RelationKind::ForeignTable => IconName::Link,
        };
        rows.insert(
            id.clone(),
            Row {
                node: Some(TreeNode::Object { connection, object }),
                icon,
                busy: false,
                muted: false,
                color: None,
            },
        );
        TreeItem::new(id, relation.name.clone())
    };
    schema.relations.iter().map(item).collect()
}

fn note(parent: &str, text: &'static str, rows: &mut Rows) -> TreeItem {
    let id = child_id(parent, "\0note");
    rows.insert(
        id.clone(),
        Row {
            node: None,
            icon: IconName::Info,
            busy: false,
            muted: true,
            color: None,
        },
    );
    TreeItem::new(id, text).disabled(true)
}
