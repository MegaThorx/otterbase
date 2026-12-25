//! Tabs to write and run SQL in.

pub mod completion;
mod editor;
mod explain;
pub mod files;
#[cfg(test)]
mod mysql_tests;
mod names;
mod outcome;
mod parameters;
mod placeholders;
mod prepare;
mod problem_list;
mod problems;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_assist;
mod toolbar;

use std::path::PathBuf;

use gpui_kit::{
    App, AppContext as _, Entity, PathPromptOptions, Window, component::setting::NumberFieldOptions,
};
use otterbase_core::sql::format::KeywordCase;
use uuid::Uuid;

pub use editor::QueryEditor;
pub use outcome::{beginning, one_line};
pub use prepare::What;

use crate::{
    registry::{
        Command, Menu, Place, Registry, Saved, Setting, SettingRow, TreeAction, TreeNode, choice,
        number, switch,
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

const IN_QUERY: Place = Place::new("In a query", has_editor);
const IN_EXPLAINABLE: Place = Place::new("In a query whose database explains", can_explain);
const IN_MEASURABLE: Place = Place::new("In a query whose database measures", can_measure);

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
        .place(IN_QUERY),
    );
    registry.command(
        Command::new("query.run_all", "Run everything", |_, cx| {
            with_active(cx, |editor, cx| editor.run_part(What::All, cx));
        })
        .menu(Menu::Query, "1 run")
        .shortcut("secondary-shift-enter")
        .place(IN_QUERY),
    );
    registry.command(
        Command::new("query.explain", "Explain", |_, cx| {
            with_active(cx, |editor, cx| editor.explain(false, cx));
        })
        .menu(Menu::Query, "2 plan")
        .shortcut("secondary-e")
        .place(IN_EXPLAINABLE),
    );
    registry.command(
        Command::new("query.explain_analyze", "Run and measure", |_, cx| {
            with_active(cx, |editor, cx| editor.explain(true, cx));
        })
        .menu(Menu::Query, "2 plan")
        .shortcut("secondary-alt-e")
        .place(IN_MEASURABLE),
    );
    register_text(registry);
    register_names(registry);
    problem_list::register(registry);
    register_transaction(registry);
    register_settings(registry);
    register_checks(registry);
    registry.command(
        Command::new("query.cancel", "Cancel", |_, cx| {
            with_active(cx, QueryEditor::cancel);
        })
        .menu(Menu::Query, "1 run")
        .shortcut("ctrl-f2")
        .place(Place::new("While a query runs", |cx| {
            let active = shell::active::<QueryEditor>(cx);
            active.is_some_and(|editor| editor.read(cx).is_running(cx))
        })),
    );
    registry.tree_action(TreeAction::new(
        "New query",
        "1 open",
        |node, _| matches!(node, TreeNode::Connection(_)),
        |node, window, cx| drop(open("", Some(node.connection()), window, cx)),
    ));
}

fn register_text(registry: &mut Registry) {
    let mut act = |command: Command| registry.command(command.place(IN_QUERY));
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

/// What can be done with the name at the cursor.
fn register_names(registry: &mut Registry) {
    let mut act = |command: Command, group| {
        let command = command.menu(Menu::Query, group).context(CONTEXT);
        registry.command(command.place(IN_QUERY));
    };
    act(
        Command::new("query.definition", "Go to definition", |window, cx| {
            in_active(window, cx, QueryEditor::go_to_definition);
        })
        .shortcut("f12"),
        "4 names",
    );
    act(
        Command::new("query.describe", "Describe the name", |window, cx| {
            in_active(window, cx, QueryEditor::show_description);
        })
        .shortcut("alt-f12"),
        "4 names",
    );
    act(
        Command::new("query.next_use", "Go to next use", |window, cx| {
            in_active(window, cx, |editor, window, cx| {
                editor.step_use(true, window, cx);
            });
        })
        .shortcut("alt-down"),
        "4 names",
    );
    act(
        Command::new("query.previous_use", "Go to previous use", |window, cx| {
            in_active(window, cx, |editor, window, cx| {
                editor.step_use(false, window, cx);
            });
        })
        .shortcut("alt-up"),
        "4 names",
    );
    act(
        Command::new("query.rename_name", "Rename the name…", |window, cx| {
            in_active(window, cx, QueryEditor::rename_name);
        })
        .shortcut("shift-f6"),
        "4 names",
    );
    act(
        Command::new("query.fixes", "Fixes and changes…", |window, cx| {
            in_active(window, cx, QueryEditor::show_fixes);
        })
        .shortcut("secondary-."),
        "5 problems",
    );
    act(
        Command::new("query.next_problem", "Go to next problem", |window, cx| {
            in_active(window, cx, |editor, window, cx| {
                editor.step_problem(true, window, cx);
            });
        })
        .shortcut("f8"),
        "5 problems",
    );
    act(
        Command::new(
            "query.previous_problem",
            "Go to previous problem",
            |window, cx| {
                in_active(window, cx, |editor, window, cx| {
                    editor.step_problem(false, window, cx);
                });
            },
        )
        .shortcut("shift-f8"),
        "5 problems",
    );
}

fn register_transaction(registry: &mut Registry) {
    registry.command(
        Command::new("query.commit", "Commit", |_, cx| {
            with_active(cx, QueryEditor::commit);
        })
        .menu(Menu::Query, "2 transaction")
        .place(Place::new("With an open transaction", |cx| {
            let active = shell::active::<QueryEditor>(cx);
            active.is_some_and(|editor| editor.read(cx).can_commit(cx))
        })),
    );
    registry.command(
        Command::new("query.rollback", "Roll back", |_, cx| {
            with_active(cx, QueryEditor::roll_back);
        })
        .menu(Menu::Query, "2 transaction")
        .place(Place::new("With an open transaction", |cx| {
            let active = shell::active::<QueryEditor>(cx);
            active.is_some_and(|editor| editor.read(cx).can_roll_back(cx))
        })),
    );
}

fn register_settings(registry: &mut Registry) {
    let mut row = |item| registry.setting(SettingRow::new("Queries", item));
    row(|_| {
        choice(
            &RUN,
            "Without a selection, run",
            "What Run does when no text is selected.",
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
            "Without it, they only come when you ask for them.",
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

/// Without a connection it stays possible, and asks for one.
fn can_explain(cx: &App) -> bool {
    let editor = shell::active::<QueryEditor>(cx);
    editor.is_some_and(|editor| editor.read(cx).can_explain(cx))
}

fn can_measure(cx: &App) -> bool {
    let editor = shell::active::<QueryEditor>(cx);
    editor.is_some_and(|editor| editor.read(cx).can_measure(cx))
}

/// One switch for each check.
fn register_checks(registry: &mut Registry) {
    let mut row = |item| registry.setting(SettingRow::new("Checks", item));
    macro_rules! check {
        ($($ix:literal)*) => {
            $(row(|_| {
                let (_, setting, title, description) = &problems::CHECKS[$ix];
                switch(setting, title, description)
            });)*
        };
    }
    check!(0 1 2 3 4 5 6 7);
    row(|_| {
        switch(
            &problems::ASK_SERVER,
            "Let the server read statements, too",
            "It finds more mistakes. Nothing is run, but servers may write mistakes into \
             their log.",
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
