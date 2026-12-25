//! What the object tree and the command palette offer for an object.

use gpui_kit::{App, Window};
use otterbase_core::{
    Capabilities,
    admin::{GrantKind, GrantObject, Grantee, MaintenanceTarget, MaintenanceTask, RoleTerms},
    catalog::{ObjectKind, ObjectName, ObjectRef, RelationKind, RoutineKind},
};

use super::{Section, can_show, maintenance, open};
use crate::{
    registry::{Registry, TreeAction, TreeNode},
    state::State,
};

pub fn register(registry: &mut Registry) {
    registry.tree_action(TreeAction::new(
        "Administration",
        "1 open",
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
        "3 show",
        |node, cx| {
            let object = can(node, |can| can.roles, cx);
            object
                .is_some_and(|it| it.kind == ObjectKind::Role || granted_on(node, it, cx).is_some())
        },
        |node, window, cx| {
            let TreeNode::Object { connection, object } = node else {
                return;
            };
            let granted = granted_on(node, object, cx);
            let tab = open(*connection, Section::Roles, window, cx);
            tab.update(cx, |tab, cx| match granted {
                Some(object) => tab.show_object(object, window, cx),
                None => tab.show_role(Grantee::Role(object.name.name.clone()), window, cx),
            });
        },
    ));
    registry.tree_action(TreeAction::new(
        "New role…",
        "2 new",
        has_roles,
        |node, window, cx| {
            let tab = open(node.connection(), Section::Roles, window, cx);
            tab.update(cx, |tab, cx| tab.new_role(cx));
        },
    ));
}

/// Whether it is the group of the roles, of a server where they can be made.
fn has_roles(node: &TreeNode, cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    let open = connections.connection(node.connection());
    matches!(node, TreeNode::Group { title: "Roles", .. })
        && open.is_some_and(|open| open.capabilities().roles)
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

fn granted_on(node: &TreeNode, object: &ObjectRef, cx: &App) -> Option<GrantObject> {
    let connections = State::global(cx).connections.read(cx);
    let open = connections.connection(node.connection())?;
    let admin = open.driver().administration()?;
    grant_object(object, &admin.terms(open.server()).roles)
}

/// `None` if privileges aren't granted on it by itself.
fn grant_object(object: &ObjectRef, terms: &RoleTerms) -> Option<GrantObject> {
    let name = &object.name;
    let (kind, name) = match object.kind {
        ObjectKind::Schema => (GrantKind::Schema, ObjectName::new("", &name.schema)),
        ObjectKind::Database => (GrantKind::Database, ObjectName::new("", &name.name)),
        ObjectKind::ForeignServer => (GrantKind::ForeignServer, ObjectName::new("", &name.name)),
        ObjectKind::Relation(_) => (GrantKind::Table, name.clone()),
        ObjectKind::Column => (GrantKind::Column, name.clone()),
        ObjectKind::Routine(RoutineKind::Procedure) if terms.has(GrantKind::Procedure) => {
            (GrantKind::Procedure, name.clone())
        }
        ObjectKind::Routine(_) => (GrantKind::Routine, name.clone()),
        ObjectKind::Sequence => (GrantKind::Sequence, name.clone()),
        ObjectKind::Type(_) => (GrantKind::Type, name.clone()),
        _ => return None,
    };
    // Where procedures are on their own, a name is enough to find them.
    let has_arguments = matches!(object.kind, ObjectKind::Routine(_));
    let detail = match has_arguments && terms.has(GrantKind::Procedure) {
        true => None,
        false => object.detail.clone(),
    };
    terms
        .has(kind)
        .then_some(GrantObject { kind, name, detail })
}

#[cfg(test)]
mod tests {
    use otterbase_core::admin::Terms;

    use super::*;

    #[test]
    fn objects_have_the_names_that_grants_use() {
        let kinds = &[
            (GrantKind::Schema, ""),
            (GrantKind::Column, ""),
            (GrantKind::Routine, ""),
        ];
        let mut terms = RoleTerms {
            kinds,
            ..Terms::default().roles
        };
        let title = |object: &ObjectRef, terms: &RoleTerms| {
            grant_object(object, terms).map(|object| (object.kind, object.title()))
        };
        let schema = ObjectRef::schema("shop");
        let is = |kind, title: &str| Some((kind, title.to_owned()));
        assert_eq!(title(&schema, &terms), is(GrantKind::Schema, "shop"));
        let name = ObjectName::new("shop", "orders");
        let object = |kind| ObjectRef::new(kind, name.clone());
        let column = object(ObjectKind::Column).with_detail("total");
        assert_eq!(
            title(&column, &terms),
            is(GrantKind::Column, "shop.orders.total")
        );
        assert_eq!(title(&object(ObjectKind::Index), &terms), None);
        // The server knows nothing about privileges on them.
        assert_eq!(title(&object(ObjectKind::Sequence), &terms), None);
        let procedure = object(ObjectKind::Routine(RoutineKind::Procedure)).with_detail("a int");
        let found = title(&procedure, &terms);
        assert_eq!(found, is(GrantKind::Routine, "shop.orders(a int)"));
        terms.kinds = &[(GrantKind::Routine, ""), (GrantKind::Procedure, "")];
        let found = title(&procedure, &terms);
        assert_eq!(found, is(GrantKind::Procedure, "shop.orders"));
    }
}
