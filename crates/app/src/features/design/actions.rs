//! What the object tree offers for changing objects.

use gpui_kit::{App, Window};
use otterbase_core::{
    catalog::{DataTypeKind, ObjectKind, ObjectName, ObjectRef, RelationKind},
    ddl::{DdlWriter, Features},
};
use uuid::Uuid;

use super::{
    execute, objects,
    table::{self, Page},
    templates::Template,
    text,
};
use crate::{
    registry::{Registry, TreeAction, TreeNode},
    state::State,
};

pub fn register(registry: &mut Registry) {
    let mut add = |title: &'static str, group: &'static str, applies, run| {
        let mut action = TreeAction::new(title, group, applies, run);
        action.danger = group == "9 remove" || title == "Delete all rows…";
        registry.tree_action(action);
    };
    add(
        "Design table",
        "1 open",
        |node, cx| is(node, cx, is_table),
        |node, window, cx| {
            with(node, |id, object| {
                table::open(id, object.name.clone(), window, cx);
            });
        },
    );
    add(
        "Design",
        "1 open",
        |node, cx| {
            is(node, cx, |kind| {
                matches!(
                    kind,
                    ObjectKind::Column
                        | ObjectKind::Constraint
                        | ObjectKind::ForeignKey
                        | ObjectKind::Index
                        | ObjectKind::Policy
                )
            })
        },
        |node, window, cx| with(node, |id, object| table::open_part(id, object, window, cx)),
    );
    add(
        "Edit definition",
        "1 open",
        |node, cx| is(node, cx, text::has_text),
        |node, window, cx| {
            with(node, |id, object| {
                text::open(id, object.clone(), window, cx);
            });
        },
    );
    add(
        "Edit…",
        "1 open",
        |node, cx| is(node, cx, objects::can_edit),
        |node, window, cx| {
            with(node, |id, object| {
                objects::edit(id, object.clone(), window, cx)
            });
        },
    );
    add(
        "Run…",
        "1 open",
        |node, cx| is(node, cx, execute::can_run),
        |node, window, cx| {
            with(node, |id, object| {
                execute::open(id, object.clone(), window, cx)
            });
        },
    );

    // In the order of the groups in the tree.
    add("New table", "2 new", can_make::<0>, make::<0>);
    add("New view", "2 new", can_make::<1>, make::<1>);
    add("New materialized view", "2 new", can_make::<2>, make::<2>);
    add("New function", "2 new", can_make::<3>, make::<3>);
    add("New procedure", "2 new", can_make::<4>, make::<4>);
    add("New trigger function", "2 new", can_make::<5>, make::<5>);
    add("New event", "2 new", can_make::<6>, make::<6>);
    add("New sequence…", "2 new", can_make::<7>, make::<7>);
    add("New enum…", "2 new", can_make::<8>, make::<8>);
    add("New domain…", "2 new", can_make::<9>, make::<9>);
    add("New composite type…", "2 new", can_make::<10>, make::<10>);
    add("New column", "2 new", can_add::<0>, add_part::<0>);
    add("New key", "2 new", can_add::<1>, add_part::<1>);
    add("New check", "2 new", can_add::<2>, add_part::<2>);
    add("New foreign key", "2 new", can_add::<3>, add_part::<3>);
    add("New index", "2 new", can_add::<4>, add_part::<4>);
    add("New policy", "2 new", can_add::<5>, add_part::<5>);
    let has_databases = |node: &TreeNode, cx: &App| {
        (matches!(node, TreeNode::Connection(_)) || is_group(node, "Databases"))
            && objects::is_open(node.connection(), cx)
            && super::has(node.connection(), cx, |has| has.databases)
    };
    let has_extensions = |node: &TreeNode, cx: &App| {
        (matches!(node, TreeNode::Connection(_)) || is_group(node, "Extensions"))
            && objects::is_open(node.connection(), cx)
            && super::has(node.connection(), cx, |has| has.extensions)
    };
    let has_schemas = |node: &TreeNode, cx: &App| {
        matches!(node, TreeNode::Connection(id)
            if objects::is_open(*id, cx) && super::has(*id, cx, |has| has.schemas))
    };
    add("New schema…", "2 new", has_schemas, |node, window, cx| {
        objects::new_schema(node.connection(), window, cx);
    });
    add(
        "New database…",
        "2 new",
        has_databases,
        |node, window, cx| {
            objects::new_database(node.connection(), window, cx);
        },
    );
    add(
        "Install extension…",
        "2 new",
        has_extensions,
        |node, window, cx| {
            objects::install_extension(node.connection(), window, cx);
        },
    );
    // Views only have triggers where those call a function.
    let has_triggers = |node: &TreeNode, cx: &App| {
        let is_view = is(node, cx, |kind| {
            kind == ObjectKind::Relation(RelationKind::View)
        });
        // SQLite has some that run instead of a change of the view.
        let on_views = super::has(node.connection(), cx, |has| has.rules || !has.routines);
        is(node, cx, is_table) || is_view && on_views || is_group(node, "Triggers")
    };
    add("New trigger", "2 new", has_triggers, |node, window, cx| {
        from_template(node, Template::Trigger, window, cx);
    });
    let has_rules = |node: &TreeNode, cx: &App| takes_rules(node, cx) || is_group(node, "Rules");
    add("New rule", "2 new", has_rules, |node, window, cx| {
        from_template(node, Template::Rule, window, cx);
    });
    let is_divided = |node: &TreeNode, cx: &App| {
        is(node, cx, |kind| {
            kind == ObjectKind::Relation(RelationKind::PartitionedTable)
        }) && super::has(node.connection(), cx, |has| has.partition_tables)
            || is_group(node, "Partitions")
    };
    add(
        "New partition…",
        "2 new",
        is_divided,
        |node, window, cx| {
            if let Some(table) = table_of(node) {
                objects::add_partition(node.connection(), table.clone(), false, window, cx);
            }
        },
    );
    add(
        "Attach a partition…",
        "2 new",
        is_divided,
        |node, window, cx| {
            if let Some(table) = table_of(node) {
                objects::add_partition(node.connection(), table.clone(), true, window, cx);
            }
        },
    );

    let is_left_to_us = |node: &TreeNode, cx: &App| {
        can_rename(node, cx)
            && !matches!(node, TreeNode::Object { connection, object }
                if crate::features::rename::can_rename(*connection, object, cx))
    };
    add(
        "Rename…",
        "7 change",
        is_left_to_us,
        |node, window, cx| {
            with(node, |id, object| {
                objects::describe(id, object.clone(), "name", window, cx)
            });
        },
    );
    add(
        "Comment…",
        "7 change",
        |node, cx| can_comment(node, cx) && !has_owners(node, cx),
        |node, window, cx| {
            with(node, |id, object| {
                objects::describe(id, object.clone(), "comment", window, cx)
            });
        },
    );
    add(
        "Comment and owner…",
        "7 change",
        |node, cx| can_comment(node, cx) && has_owners(node, cx),
        |node, window, cx| {
            with(node, |id, object| {
                objects::describe(id, object.clone(), "comment", window, cx)
            });
        },
    );
    add(
        "Duplicate…",
        "7 change",
        |node, cx| is(node, cx, is_own_table),
        |node, window, cx| {
            with(node, |id, object| {
                objects::duplicate(id, object.name.clone(), window, cx)
            });
        },
    );
    add("Detach…", "7 change", is_partition, |node, window, cx| {
        with(node, |id, object| {
            objects::detach_partition(id, object.name.clone(), window, cx);
        });
    });
    add(
        "Update…",
        "7 change",
        |node, cx| is(node, cx, |kind| kind == ObjectKind::Extension),
        |node, window, cx| {
            with(node, |id, object| {
                objects::update_extension(id, &object.name.name, window, cx);
            });
        },
    );
    add(
        "Delete all rows…",
        "4 data",
        |node, cx| is(node, cx, is_own_table),
        |node, window, cx| {
            with(node, |id, object| {
                objects::truncate(id, object.name.clone(), window, cx)
            });
        },
    );
    add(
        "Drop…",
        "9 remove",
        |node, cx| {
            let is_schema = is(node, cx, |kind| kind == ObjectKind::Schema);
            is(node, cx, objects::can_drop)
                && (!is_schema || super::has(node.connection(), cx, |has| has.schemas))
        },
        |node, window, cx| {
            with(node, |id, object| {
                objects::drop_object(id, object.clone(), window, cx)
            });
        },
    );
}

/// Whether it is an object of such a kind, in a database that can be changed
/// here.
fn is(node: &TreeNode, cx: &App, matches: fn(ObjectKind) -> bool) -> bool {
    matches!(node, TreeNode::Object { object, .. } if matches(object.kind))
        && super::writer(node.connection(), cx).is_some()
}

fn with(node: &TreeNode, act: impl FnOnce(Uuid, &ObjectRef)) {
    if let TreeNode::Object { connection, object } = node {
        act(*connection, object);
    }
}

fn is_own_table(kind: ObjectKind) -> bool {
    matches!(
        kind,
        ObjectKind::Relation(RelationKind::Table | RelationKind::PartitionedTable)
    )
}

fn is_table(kind: ObjectKind) -> bool {
    is_own_table(kind) || kind == ObjectKind::Relation(RelationKind::ForeignTable)
}

fn takes_rules(node: &TreeNode, cx: &App) -> bool {
    is(node, cx, |kind| {
        is_table(kind) || kind == ObjectKind::Relation(RelationKind::View)
    }) && super::has(node.connection(), cx, |has| has.rules)
}

fn can_rename(node: &TreeNode, cx: &App) -> bool {
    is(node, cx, objects::can_describe) && allows(node, cx, |ddl, kind| ddl.can_rename(kind))
}

fn can_comment(node: &TreeNode, cx: &App) -> bool {
    is(node, cx, objects::can_describe) && allows(node, cx, |ddl, kind| ddl.has_comment(kind))
}

fn has_owners(node: &TreeNode, cx: &App) -> bool {
    super::has(node.connection(), cx, |has| has.owners)
}

fn allows(node: &TreeNode, cx: &App, ask: fn(&dyn DdlWriter, ObjectKind) -> bool) -> bool {
    let TreeNode::Object { connection, object } = node else {
        return false;
    };
    super::writer(*connection, cx).is_some_and(|ddl| ask(ddl, object.kind))
}

fn is_partition(node: &TreeNode, cx: &App) -> bool {
    let TreeNode::Object { connection, object } = node else {
        return false;
    };
    let catalog = State::global(cx).catalogs.read(cx).catalog(*connection);
    let table = catalog.as_ref().and_then(|c| c.relation(&object.name));
    is(node, cx, is_table) && table.is_some_and(|table| table.partition_of.is_some())
}

fn from_template(node: &TreeNode, template: Template, window: &mut Window, cx: &mut App) {
    if let Some(table) = table_of(node) {
        let id = node.connection();
        text::create(id, template, &table.schema, Some(table), window, cx);
    }
}

/// The table of a row, or of a group such as its columns.
fn table_of(node: &TreeNode) -> Option<&ObjectName> {
    match node {
        TreeNode::Object { object, .. } => Some(&object.name),
        TreeNode::Group { of, .. } => (!of.name.is_empty()).then_some(of),
        TreeNode::Connection(_) | TreeNode::Folder(_) => None,
    }
}

fn is_group(node: &TreeNode, title: &str) -> bool {
    matches!(node, TreeNode::Group { title: other, .. } if *other == title)
}

/// What can be added to a table, with the group it is in.
const PARTS: [(&str, Page); 6] = [
    ("Columns", Page::Columns),
    ("Keys and checks", Page::Keys),
    ("Keys and checks", Page::Checks),
    ("Foreign keys", Page::ForeignKeys),
    ("Indexes", Page::Indexes),
    ("Policies", Page::Policies),
];

fn can_add<const IX: usize>(node: &TreeNode, cx: &App) -> bool {
    let (group, page) = PARTS[IX];
    let (true, Some(name)) = (is_group(node, group), table_of(node)) else {
        return false;
    };
    let catalog = State::global(cx).catalogs.read(cx);
    let catalog = catalog.catalog(node.connection());
    // Views have columns, too.
    let kind = catalog.and_then(|catalog| Some(catalog.relation(name)?.kind));
    kind.is_some_and(|kind| is_table(ObjectKind::Relation(kind)))
        && super::writer(node.connection(), cx)
            .is_some_and(|ddl| Page::all(&ddl.features()).contains(&page))
}

fn add_part<const IX: usize>(node: &TreeNode, window: &mut Window, cx: &mut App) {
    if let Some(name) = table_of(node) {
        table::add_part(node.connection(), name, PARTS[IX].1, window, cx);
    }
}

/// What there is to make in a schema.
#[derive(Clone, Copy)]
enum New {
    Table,
    Text(Template),
    Sequence,
    Type(DataTypeKind),
}

impl New {
    fn is_there(self, has: &Features) -> bool {
        match self {
            Self::Table => true,
            Self::Text(template) => template.is_there(has),
            Self::Sequence => !has.sequences.is_empty(),
            Self::Type(_) => has.types,
        }
    }
}

/// With the group in the tree that they end up in.
const NEW: [(&str, New); 11] = [
    ("Tables", New::Table),
    ("Views", New::Text(Template::View)),
    ("Materialized views", New::Text(Template::MaterializedView)),
    ("Functions", New::Text(Template::Function)),
    ("Procedures", New::Text(Template::Procedure)),
    ("Functions", New::Text(Template::TriggerFunction)),
    ("Events", New::Text(Template::Event)),
    ("Sequences", New::Sequence),
    ("Types", New::Type(DataTypeKind::Enum)),
    ("Types", New::Type(DataTypeKind::Domain)),
    ("Types", New::Type(DataTypeKind::Composite)),
];

/// The schema itself, or its group for such objects.
fn can_make<const IX: usize>(node: &TreeNode, cx: &App) -> bool {
    let (group, new) = NEW[IX];
    let is_place = is_group(node, group)
        || matches!(node, TreeNode::Object { object, .. } if object.kind == ObjectKind::Schema);
    let ddl = super::writer(node.connection(), cx).filter(|_| is_place);
    ddl.is_some_and(|ddl| new.is_there(&ddl.features()))
}

fn make<const IX: usize>(node: &TreeNode, window: &mut Window, cx: &mut App) {
    let schema = match node {
        TreeNode::Object { object, .. } => &object.name.schema,
        TreeNode::Group { of, .. } => &of.schema,
        TreeNode::Connection(_) | TreeNode::Folder(_) => return,
    };
    create(NEW[IX].1, node.connection(), schema, window, cx);
}

fn create(new: New, connection: Uuid, schema: &str, window: &mut Window, cx: &mut App) {
    match new {
        New::Table => drop(table::create(connection, schema, window, cx)),
        New::Text(template) => {
            // One that would run at once needs a table that is there.
            let table: Option<&ObjectName> = None;
            drop(text::create(
                connection, template, schema, table, window, cx,
            ));
        }
        New::Sequence => objects::new_sequence(connection, schema, window, cx),
        New::Type(kind) => objects::new_type(connection, schema, kind, window, cx),
    }
}
