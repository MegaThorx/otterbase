//! What the object tree and the command palette offer for an object.

use gpui_kit::{App, Window};
use otterbase_core::{
    Capabilities,
    admin::{GrantKind, GrantObject, Grantee, MaintenanceTarget, MaintenanceTask},
    catalog::{ObjectKind, ObjectName, ObjectRef, RelationKind},
};

use super::{Section, can_show, maintenance, open};
use crate::{
    registry::{Registry, TreeAction, TreeNode},
    state::State,
};

pub fn register(registry: &mut Registry) {
    registry.tree_action(TreeAction::new(
        "Administration",
        "5 admin",
        |node, cx| matches!(node, TreeNode::Connection(id) if can_show(Some(*id), Section::Dashboard, cx)),
        |node, window, cx| {
            open(node.connection(), Section::Dashboard, window, cx);
        },
    ));
    registry.tree_action(TreeAction::new(
        "Refresh its rows…",
        "5 admin",
        |node, cx| is_maintained(node, |kind| kind == RelationKind::MaterializedView, cx),
        |node, window, cx| {
            let task = MaintenanceTask::Refresh {
                concurrently: false,
            };
            maintain(node, task, window, cx);
        },
    ));
    registry.tree_action(TreeAction::new(
        "Vacuum…",
        "5 admin",
        |node, cx| fits(node, &maintenance::VACUUM, cx),
        |node, window, cx| maintain(node, maintenance::VACUUM, window, cx),
    ));
    registry.tree_action(TreeAction::new(
        "Analyze…",
        "5 admin",
        |node, cx| fits(node, &MaintenanceTask::Analyze, cx),
        |node, window, cx| maintain(node, MaintenanceTask::Analyze, window, cx),
    ));
    registry.tree_action(TreeAction::new(
        "Optimize…",
        "5 admin",
        |node, cx| fits(node, &MaintenanceTask::Optimize, cx),
        |node, window, cx| maintain(node, MaintenanceTask::Optimize, window, cx),
    ));
    registry.tree_action(TreeAction::new(
        "Check…",
        "5 admin",
        |node, cx| fits(node, &maintenance::CHECK, cx),
        |node, window, cx| maintain(node, maintenance::CHECK, window, cx),
    ));
    registry.tree_action(TreeAction::new(
        "Rebuild indexes…",
        "5 admin",
        |node, cx| fits(node, &REINDEX, cx),
        |node, window, cx| maintain(node, REINDEX, window, cx),
    ));
    registry.tree_action(TreeAction::new(
        "Rebuild…",
        "5 admin",
        |node, cx| {
            can(node, |can| can.maintenance, cx).is_some_and(|it| it.kind == ObjectKind::Index)
                && knows(node, &REINDEX, cx)
        },
        |node, window, cx| maintain(node, REINDEX, window, cx),
    ));
    registry.tree_action(TreeAction::new(
        "Privileges",
        "6 privileges",
        |node, cx| {
            let object = can(node, |can| can.roles, cx);
            object.is_some_and(|it| it.kind == ObjectKind::Role || grant_object(it).is_some())
        },
        |node, window, cx| {
            let TreeNode::Object { connection, object } = node else {
                return;
            };
            let tab = open(*connection, Section::Roles, window, cx);
            tab.update(cx, |tab, cx| match grant_object(object) {
                Some(object) => tab.show_object(object, window, cx),
                None => tab.show_role(Grantee::Role(object.name.name.clone()), window, cx),
            });
        },
    ));
}

const REINDEX: MaintenanceTask = MaintenanceTask::Reindex { concurrently: true };

/// The object, if its server supports this.
fn can<'a>(
    node: &'a TreeNode,
    supports: fn(&Capabilities) -> bool,
    cx: &App,
) -> Option<&'a ObjectRef> {
    let TreeNode::Object { connection, object } = node else {
        return None;
    };
    let connections = State::global(cx).connections.read(cx);
    let open = connections.connection(*connection)?;
    supports(open.capabilities()).then_some(object)
}

fn is_maintained(node: &TreeNode, fits: fn(RelationKind) -> bool, cx: &App) -> bool {
    let object = can(node, |can| can.maintenance, cx);
    object.is_some_and(|object| matches!(object.kind, ObjectKind::Relation(kind) if fits(kind)))
}

/// Whether it is a table that the server can do this with.
fn fits(node: &TreeNode, task: &MaintenanceTask, cx: &App) -> bool {
    is_maintained(node, has_rows, cx) && knows(node, task, cx)
}

fn knows(node: &TreeNode, task: &MaintenanceTask, cx: &App) -> bool {
    let TreeNode::Object { connection, object } = node else {
        return false;
    };
    maintenance::statement(*connection, task, Some(&target(object)), cx).is_some()
}

fn target(object: &ObjectRef) -> MaintenanceTarget {
    match (object.kind, &object.detail) {
        (ObjectKind::Index, Some(index)) => {
            MaintenanceTarget::Index(ObjectName::new(&object.name.schema, index))
        }
        _ => MaintenanceTarget::Table(object.name.clone()),
    }
}

fn has_rows(kind: RelationKind) -> bool {
    matches!(
        kind,
        RelationKind::Table | RelationKind::PartitionedTable | RelationKind::MaterializedView
    )
}

fn maintain(node: &TreeNode, task: MaintenanceTask, window: &mut Window, cx: &mut App) {
    let TreeNode::Object { connection, object } = node else {
        return;
    };
    maintenance::ask(*connection, task, Some(target(object)), window, cx);
}

/// `None` if privileges aren't granted on it by itself.
fn grant_object(object: &ObjectRef) -> Option<GrantObject> {
    let name = &object.name;
    let (kind, name) = match object.kind {
        ObjectKind::Schema => (GrantKind::Schema, ObjectName::new("", &name.schema)),
        ObjectKind::Database => (GrantKind::Database, ObjectName::new("", &name.name)),
        ObjectKind::ForeignServer => (GrantKind::ForeignServer, ObjectName::new("", &name.name)),
        ObjectKind::Relation(_) => (GrantKind::Table, name.clone()),
        ObjectKind::Column => (GrantKind::Column, name.clone()),
        ObjectKind::Routine(_) => (GrantKind::Routine, name.clone()),
        ObjectKind::Sequence => (GrantKind::Sequence, name.clone()),
        ObjectKind::Type(_) => (GrantKind::Type, name.clone()),
        _ => return None,
    };
    Some(GrantObject {
        kind,
        name,
        detail: object.detail.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_have_the_names_that_grants_use() {
        let title = |object: ObjectRef| grant_object(&object).map(|object| object.title());
        assert_eq!(title(ObjectRef::schema("shop")).as_deref(), Some("shop"));
        let name = ObjectName::new("shop", "orders");
        let column = ObjectRef::new(ObjectKind::Column, name.clone()).with_detail("total");
        assert_eq!(title(column).as_deref(), Some("shop.orders.total"));
        assert_eq!(title(ObjectRef::new(ObjectKind::Index, name)), None);
    }
}
