//! Tabs to write and run SQL in.

mod editor;

use gpui_kit::{App, Entity, Window, component::setting::NumberFieldOptions};
use otterbase_core::catalog::ObjectKind;
use uuid::Uuid;

pub use editor::QueryEditor;

use crate::{
    registry::{Command, Menu, Registry, Saved, Setting, SettingRow, TreeAction, TreeNode, number},
    shell,
    state::State,
    ui,
};

/// Rows fetched at first and each time the end of the grid comes near.
pub static PAGE_ROWS: Setting<u32> = Setting::new("query.page_rows", 10_000);

pub fn register(registry: &mut Registry) {
    registry.document::<QueryEditor>();
    registry.command(
        Command::new("query.new", "New query", |window, cx| {
            let connection = State::global(cx).connections.read(cx).active();
            open("", connection, window, cx);
        })
        .menu(Menu::File, "1 new")
        .shortcut("secondary-t"),
    );
    registry.command(
        Command::new("query.run", "Run", |_, cx| {
            with_active(cx, QueryEditor::run)
        })
        .menu(Menu::Query, "1 run")
        .shortcut("secondary-enter")
        .enabled(|cx| shell::active::<QueryEditor>(cx).is_some()),
    );
    registry.command(
        Command::new("query.cancel", "Cancel", |_, cx| {
            with_active(cx, QueryEditor::cancel);
        })
        .menu(Menu::Query, "1 run")
        .shortcut("ctrl-f2")
        .enabled(|cx| {
            let active = shell::active::<QueryEditor>(cx);
            active.is_some_and(|editor| editor.read(cx).is_running(cx))
        }),
    );
    registry.tree_action(
        TreeAction::new("Open data", "1 open", is_relation, open_data).on_double_click(),
    );
    registry.tree_action(TreeAction::new(
        "New query",
        "1 open",
        |node, _| matches!(node, TreeNode::Connection(_)),
        |node, window, cx| drop(open("", Some(node.connection()), window, cx)),
    ));
    registry.setting(SettingRow::new("Queries", |_| {
        number(
            &PAGE_ROWS,
            "Rows to load at once",
            "More rows follow when you scroll down.",
            NumberFieldOptions {
                min: 100.,
                max: 1_000_000.,
                step: 1000.,
            },
        )
    }));
}

/// Opens a tab with this text.
pub fn open(
    text: &str,
    connection: Option<Uuid>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<QueryEditor> {
    let saved = Saved {
        connection,
        text: text.to_owned(),
        ..Saved::default()
    };
    shell::open(saved, window, cx)
}

fn with_active(cx: &mut App, act: fn(&mut QueryEditor, &mut gpui_kit::Context<QueryEditor>)) {
    if let Some(editor) = shell::active::<QueryEditor>(cx) {
        editor.update(cx, act);
    }
}

fn is_relation(node: &TreeNode, _: &App) -> bool {
    matches!(node, TreeNode::Object { object, .. } if matches!(object.kind, ObjectKind::Relation(_)))
}

fn open_data(node: &TreeNode, window: &mut Window, cx: &mut App) {
    if let TreeNode::Object { connection, object } = node
        && let Some(dialect) = ui::dialect(*connection, cx)
    {
        let name = ui::sql_name(object, dialect);
        let editor = open(
            &format!("select * from {name};\n"),
            Some(*connection),
            window,
            cx,
        );
        editor.update(cx, QueryEditor::run);
    }
}
