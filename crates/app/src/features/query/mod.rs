//! Tabs to write and run SQL in.

mod completion;
mod editor;
mod files;
#[cfg(test)]
mod mysql_tests;
mod outcome;
mod parameters;
mod placeholders;
mod prepare;
#[cfg(test)]
mod tests;
mod toolbar;

use std::path::PathBuf;

use gpui_kit::{
    App, AppContext as _, ClipboardItem, Entity, PathPromptOptions, Window,
    component::setting::NumberFieldOptions,
};
use otterbase_core::{
    catalog::{ObjectKind, ObjectRef},
    sql::format::KeywordCase,
};
use uuid::Uuid;

pub use editor::QueryEditor;
pub use outcome::one_line;
pub use prepare::What;

use crate::{
    registry::{
        Command, Menu, Registry, Saved, Setting, SettingRow, TreeAction, TreeNode, choice, number,
        switch,
    },
    shell,
    state::{State, notices},
};

/// The key context of a query tab.
const CONTEXT: &str = "QueryEditor";

/// Rows fetched at first and each time the end of the grid comes near.
pub static PAGE_ROWS: Setting<u32> = Setting::new("query.page_rows", 10_000);

/// What Run does when nothing is selected.
static RUN: Setting<What> = Setting::new("query.run", What::Statement);
static KEYWORDS: Setting<KeywordCase> = Setting::new("query.keywords", KeywordCase::Keep);
static INDENT: Setting<u32> = Setting::new("query.indent", 4);
/// Offer completions while typing.
static SUGGEST: Setting<bool> = Setting::new("query.suggest", true);
static ALIASES: Setting<bool> = Setting::new("query.aliases", true);
/// For new tabs.
static MANUAL_COMMIT: Setting<bool> = Setting::new("query.manual_commit", false);

type Act = fn(&mut QueryEditor, &mut Window, &mut gpui_kit::Context<QueryEditor>);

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
        .enabled(has_editor),
    );
    registry.command(
        Command::new("query.run_all", "Run everything", |_, cx| {
            with_active(cx, |editor, cx| editor.run_part(What::All, cx));
        })
        .menu(Menu::Query, "1 run")
        .shortcut("secondary-shift-enter")
        .enabled(has_editor),
    );
    register_text(registry);
    register_transaction(registry);
    register_settings(registry);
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
    registry.tree_action(TreeAction::new(
        "Copy name",
        "3 copy",
        |node, _| matches!(node, TreeNode::Object { .. }),
        copy_name,
    ));
}

fn register_text(registry: &mut Registry) {
    let mut act = |command: Command| registry.command(command.enabled(has_editor));
    act(Command::new("query.format", "Format SQL", |window, cx| {
        in_active(window, cx, QueryEditor::format);
    })
    .menu(Menu::Query, "3 text")
    .shortcut("alt-shift-f"));
    act(Command::new(
        "query.comment",
        "Comment or uncomment lines",
        |window, cx| {
            in_active(window, cx, QueryEditor::toggle_comment);
        },
    )
    .menu(Menu::Query, "3 text")
    .shortcut("secondary-/")
    .context(CONTEXT));
    act(
        Command::new("query.complete", "Show completions", |window, cx| {
            in_active(window, cx, QueryEditor::complete);
        })
        .menu(Menu::Query, "3 text")
        .shortcut("ctrl-space")
        .context(CONTEXT),
    );
    act(Command::new("query.save", "Save to file", |window, cx| {
        in_active(window, cx, QueryEditor::save_file);
    })
    .menu(Menu::File, "2 file")
    .shortcut("secondary-s")
    .context(CONTEXT));
    act(
        Command::new("query.save_as", "Save to another file…", |window, cx| {
            in_active(window, cx, QueryEditor::save_file_as);
        })
        .menu(Menu::File, "2 file")
        .shortcut("secondary-shift-s")
        .context(CONTEXT),
    );
    act(Command::new("query.rename", "Rename tab…", |window, cx| {
        in_active(window, cx, QueryEditor::rename);
    })
    .menu(Menu::File, "2 file")
    .shortcut("f2")
    .context(CONTEXT));
    registry.command(
        Command::new("query.open", "Open file…", choose_files)
            .menu(Menu::File, "2 file")
            .shortcut("secondary-o"),
    );
}

fn register_transaction(registry: &mut Registry) {
    registry.command(
        Command::new("query.commit", "Commit", |_, cx| {
            with_active(cx, QueryEditor::commit);
        })
        .menu(Menu::Query, "2 transaction")
        .enabled(|cx| {
            let active = shell::active::<QueryEditor>(cx);
            active.is_some_and(|editor| editor.read(cx).can_commit(cx))
        }),
    );
    registry.command(
        Command::new("query.rollback", "Roll back", |_, cx| {
            with_active(cx, QueryEditor::roll_back);
        })
        .menu(Menu::Query, "2 transaction")
        .enabled(|cx| {
            let active = shell::active::<QueryEditor>(cx);
            active.is_some_and(|editor| editor.read(cx).can_roll_back(cx))
        }),
    );
}

fn register_settings(registry: &mut Registry) {
    let mut row = |item| registry.setting(SettingRow::new("Queries", item));
    row(|_| {
        choice(
            &RUN,
            "Without a selection, run",
            "What Ctrl+Enter does when no text is selected.",
            &[
                (What::Statement, "The statement at the cursor"),
                (What::Selection, "Everything"),
            ],
        )
    });
    row(|_| {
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
    });
    row(|_| {
        switch(
            &MANUAL_COMMIT,
            "Commit by hand in new tabs",
            "Changes then only last once you press Commit.",
        )
    });
    row(|_| {
        switch(
            &SUGGEST,
            "Suggest while typing",
            "Without it, press Ctrl+Space to see suggestions.",
        )
    });
    row(|_| {
        switch(
            &ALIASES,
            "Add an alias to suggested tables",
            "For example “order_items oi”.",
        )
    });
    row(|_| {
        choice(
            &KEYWORDS,
            "Case of keywords",
            "For formatting and suggestions.",
            &[
                (KeywordCase::Keep, "As typed"),
                (KeywordCase::Upper, "UPPER CASE"),
                (KeywordCase::Lower, "lower case"),
            ],
        )
    });
    row(|_| {
        number(
            &INDENT,
            "Indent when formatting",
            "Spaces for each level.",
            NumberFieldOptions {
                min: 1.,
                max: 8.,
                step: 1.,
            },
        )
    });
}

fn has_editor(cx: &App) -> bool {
    shell::active::<QueryEditor>(cx).is_some()
}

/// Asks for files and opens each in a tab.
fn choose_files(window: &mut Window, cx: &mut App) {
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some("Open".into()),
    });
    let window = window.window_handle();
    cx.spawn(async move |cx| match chosen.await {
        Ok(Ok(Some(paths))) => {
            let _ = window.update(cx, |_, window, cx| open_files(paths, window, cx));
        }
        Ok(Err(error)) => cx.update(|cx| {
            notices::error("The file dialog can't be shown", error.to_string(), cx);
        }),
        _ => {}
    })
    .detach();
}

/// Opens each file in a tab of its own.
pub fn open_files(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let window = window.window_handle();
    for path in paths {
        cx.spawn(async move |cx| {
            let from = path.clone();
            let text = cx.background_spawn(async move { files::read(&from) });
            let text = text.await;
            let _ = window.update(cx, |_, window, cx| match text {
                Ok(text) => {
                    let connection = State::global(cx).connections.read(cx).active();
                    let link = files::FileLink {
                        path,
                        hash: files::hash(&text),
                    };
                    let state = serde_json::json!({ "file": link });
                    let saved = Saved {
                        connection,
                        state,
                        text,
                    };
                    let _: Entity<QueryEditor> = shell::open(saved, window, cx);
                }
                Err(error) => notices::error("The file wasn't opened", error, cx),
            });
        })
        .detach();
    }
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

fn in_active(window: &mut Window, cx: &mut App, act: Act) {
    if let Some(editor) = shell::active::<QueryEditor>(cx) {
        editor.update(cx, |editor, cx| act(editor, window, cx));
    }
}

fn is_relation(node: &TreeNode, _: &App) -> bool {
    matches!(node, TreeNode::Object { object, .. } if matches!(object.kind, ObjectKind::Relation(_)))
}

/// The name as it has to be written in SQL.
fn quoted(connection: Uuid, object: &ObjectRef, cx: &App) -> Option<String> {
    let connections = State::global(cx).connections.read(cx);
    let dialect = connections.connection(connection)?.dialect();
    Some(match object.kind {
        ObjectKind::Schema => dialect.identifier(&object.name.schema),
        _ => dialect.qualified_name(&object.name.schema, &object.name.name),
    })
}

fn open_data(node: &TreeNode, window: &mut Window, cx: &mut App) {
    if let TreeNode::Object { connection, object } = node
        && let Some(name) = quoted(*connection, object, cx)
    {
        let editor = open(
            &format!("select * from {name};\n"),
            Some(*connection),
            window,
            cx,
        );
        editor.update(cx, QueryEditor::run);
    }
}

fn copy_name(node: &TreeNode, _: &mut Window, cx: &mut App) {
    if let TreeNode::Object { connection, object } = node
        && let Some(name) = quoted(*connection, object, cx)
    {
        cx.write_to_clipboard(ClipboardItem::new_string(name));
    }
}
