//! What the object tree offers for changing objects.

use gpui_kit::{
    App, SharedString, Window,
    component::{WindowExt as _, h_flex, v_flex},
    prelude::*,
    px,
};
use otterbase_core::{
    catalog::{DataTypeKind, ObjectKind, ObjectName, ObjectRef, RelationKind},
    ddl::{DdlWriter, Features},
};
use uuid::Uuid;

use super::{execute, objects, table, templates::Template, text};
use crate::{
    registry::{Registry, TreeAction, TreeNode},
    state::State,
};

/// Besides everything that changes how an object is called or described.
const RARE: &[&str] = &[
    "Install extension…",
    "New trigger",
    "New rule",
    "New partition…",
    "Attach a partition…",
];

pub fn register(registry: &mut Registry) {
    let mut add = |title: &'static str, group: &'static str, applies, run| {
        let mut action = TreeAction::new(title, group, applies, run);
        action.danger = group == "9 remove";
        // Next to “Drop…” it would be too easy to hit.
        action.rare = group == "8 edit" || title == "Delete all rows…" || RARE.contains(&title);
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

    let is_schema = |node: &TreeNode, cx: &App| is(node, cx, |kind| kind == ObjectKind::Schema);
    add("New table", "4 new", is_schema, |node, window, cx| {
        with(node, |id, object| {
            table::create(id, &object.name.schema, window, cx);
        });
    });
    add("New…", "4 new", is_schema, |node, window, cx| {
        with(node, |id, object| {
            choose(id, object.name.schema.clone(), window, cx)
        });
    });
    let has_databases = |node: &TreeNode, cx: &App| {
        matches!(node, TreeNode::Connection(id)
            if objects::is_open(*id, cx) && super::has(*id, cx, |has| has.databases))
    };
    let has_extensions = |node: &TreeNode, cx: &App| {
        matches!(node, TreeNode::Connection(id)
            if objects::is_open(*id, cx) && super::has(*id, cx, |has| has.extensions))
    };
    let has_schemas = |node: &TreeNode, cx: &App| {
        matches!(node, TreeNode::Connection(id)
            if objects::is_open(*id, cx) && super::has(*id, cx, |has| has.schemas))
    };
    add("New schema…", "4 new", has_schemas, |node, window, cx| {
        objects::new_schema(node.connection(), window, cx);
    });
    add(
        "New database…",
        "4 new",
        has_databases,
        |node, window, cx| {
            objects::new_database(node.connection(), window, cx);
        },
    );
    add(
        "Install extension…",
        "4 new",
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
        is(node, cx, is_table) || is_view && on_views
    };
    add("New trigger", "4 new", has_triggers, |node, window, cx| {
        from_template(node, Template::Trigger, window, cx);
    });
    add("New rule", "4 new", takes_rules, |node, window, cx| {
        from_template(node, Template::Rule, window, cx);
    });
    let is_divided = |node: &TreeNode, cx: &App| {
        is(node, cx, |kind| {
            kind == ObjectKind::Relation(RelationKind::PartitionedTable)
        }) && super::has(node.connection(), cx, |has| has.partition_tables)
    };
    add(
        "New partition…",
        "4 new",
        is_divided,
        |node, window, cx| {
            with(node, |id, object| {
                objects::add_partition(id, object.name.clone(), false, window, cx);
            });
        },
    );
    add(
        "Attach a partition…",
        "4 new",
        is_divided,
        |node, window, cx| {
            with(node, |id, object| {
                objects::add_partition(id, object.name.clone(), true, window, cx);
            });
        },
    );

    let is_left_to_us = |node: &TreeNode, cx: &App| {
        can_rename(node, cx)
            && !matches!(node, TreeNode::Object { connection, object }
                if crate::features::rename::can_rename(*connection, object, cx))
    };
    add("Rename…", "8 edit", is_left_to_us, |node, window, cx| {
        with(node, |id, object| {
            objects::describe(id, object.clone(), "name", window, cx)
        });
    });
    add(
        "Comment…",
        "8 edit",
        |node, cx| can_comment(node, cx) && !has_owners(node, cx),
        |node, window, cx| {
            with(node, |id, object| {
                objects::describe(id, object.clone(), "comment", window, cx)
            });
        },
    );
    add(
        "Comment and owner…",
        "8 edit",
        |node, cx| can_comment(node, cx) && has_owners(node, cx),
        |node, window, cx| {
            with(node, |id, object| {
                objects::describe(id, object.clone(), "comment", window, cx)
            });
        },
    );
    add(
        "Duplicate…",
        "8 edit",
        |node, cx| is(node, cx, is_own_table),
        |node, window, cx| {
            with(node, |id, object| {
                objects::duplicate(id, object.name.clone(), window, cx)
            });
        },
    );
    add("Detach…", "8 edit", is_partition, |node, window, cx| {
        with(node, |id, object| {
            objects::detach_partition(id, object.name.clone(), window, cx);
        });
    });
    add(
        "Update…",
        "8 edit",
        |node, cx| is(node, cx, |kind| kind == ObjectKind::Extension),
        |node, window, cx| {
            with(node, |id, object| {
                objects::update_extension(id, &object.name.name, window, cx);
            });
        },
    );
    add(
        "Delete all rows…",
        "9 remove",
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
    with(node, |id, object| {
        text::create(
            id,
            template,
            &object.name.schema,
            Some(&object.name),
            window,
            cx,
        );
    });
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

const NEW: [(&str, New); 11] = [
    ("Table", New::Table),
    ("View", New::Text(Template::View)),
    ("Materialized view", New::Text(Template::MaterializedView)),
    ("Function", New::Text(Template::Function)),
    ("Procedure", New::Text(Template::Procedure)),
    ("Trigger function", New::Text(Template::TriggerFunction)),
    ("Event", New::Text(Template::Event)),
    ("Sequence", New::Sequence),
    ("Enum", New::Type(DataTypeKind::Enum)),
    ("Domain", New::Type(DataTypeKind::Domain)),
    ("Composite type", New::Type(DataTypeKind::Composite)),
];

fn choose(connection: Uuid, schema: String, window: &mut Window, cx: &mut App) {
    let Some(ddl) = super::writer(connection, cx) else {
        return;
    };
    let has = ddl.features();
    let all = NEW.into_iter().filter(|(_, new)| new.is_there(&has));
    let all: Vec<_> = all.collect();
    let title = SharedString::from(format!("New in {schema}"));
    crate::ui::open_dialog(window, cx, move |dialog, _, _| {
        let button = |(name, new): (&'static str, New)| {
            let schema = schema.clone();
            crate::ui::button(name)
                .label(name)
                .outline()
                .flex_1()
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let schema = schema.clone();
                    window.defer(cx, move |window, cx| {
                        create(new, connection, &schema, window, cx);
                    });
                })
        };
        let lines = all.chunks(2).map(|pair| {
            h_flex()
                .w_full()
                .gap_2()
                .children(pair.iter().map(|one| button(*one)))
        });
        dialog
            .title(title.clone())
            .w(px(420.))
            .child(v_flex().gap_2().children(lines.collect::<Vec<_>>()))
    });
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
