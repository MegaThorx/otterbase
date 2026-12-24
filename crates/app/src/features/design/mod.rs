//! Designs tables, and edits the definitions of everything else.

mod dialog;
mod form;
mod known;
mod pane;
mod runner;
pub mod table;

use otterbase_core::catalog::{ObjectKind, RelationKind};

use crate::registry::{Registry, TreeAction, TreeNode};

pub fn register(registry: &mut Registry) {
    registry.document::<table::TableDesigner>();
    registry.tree_action(TreeAction::new(
        "Design table",
        "1 open",
        |node, _| is_table(node),
        |node, window, cx| {
            if let TreeNode::Object { connection, object } = node {
                table::open(*connection, object.name.clone(), window, cx);
            }
        },
    ));
}

fn is_table(node: &TreeNode) -> bool {
    let TreeNode::Object { object, .. } = node else {
        return false;
    };
    matches!(
        object.kind,
        ObjectKind::Relation(
            RelationKind::Table | RelationKind::PartitionedTable | RelationKind::ForeignTable
        )
    )
}
