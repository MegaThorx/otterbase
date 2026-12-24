//! The page with the jobs that run by themselves, and the dialog for one.
//! What runs them is in [`crate::schedule`].

mod editor;
mod mail;
mod page;
mod scheduler;

use std::path::{Path, PathBuf};

use gpui_kit::{App, Entity, Window};
use otterbase_core::{
    schedule::Step,
    transfer::{ImportMode, Job},
};
use uuid::Uuid;

use self::page::SchedulePage;
use crate::{
    features::query::QueryEditor,
    registry::{Command, Document as _, Menu, Place, Registry},
    shell,
    state::{State, notices},
    ui,
};

pub fn register(registry: &mut Registry) {
    registry.document::<SchedulePage>();
    registry.command(
        Command::new(
            "schedule.open",
            "Scheduled jobs",
            shell::show_single::<SchedulePage>,
        )
        .menu(Menu::Data, "2 schedule"),
    );
    registry.command(
        Command::new("schedule.sql", "Run this SQL on a schedule…", |_, cx| {
            if let Some(editor) = shell::active::<QueryEditor>(cx) {
                add_sql(&editor, cx);
            }
        })
        .menu(Menu::Query, "9 schedule")
        .place(Place::new("In a query", |cx| {
            let editor = shell::active::<QueryEditor>(cx);
            editor.is_some_and(|editor| {
                let editor = editor.read(cx);
                editor.connection().is_some() && !editor.selection_or_all(cx).trim().is_empty()
            })
        })),
    );
    mail::register(registry);
    registry.on_start(|_, cx| scheduler::start(cx));
}

/// The same with what is selected in a query, or all of it.
pub fn add_sql(editor: &Entity<QueryEditor>, cx: &mut App) {
    let editor = editor.read(cx);
    let sql = editor.selection_or_all(cx);
    if let Some(connection) = editor.connection() {
        add(connection, editor::sql_job(sql), cx);
    }
}

/// Opens the dialog to put a job on a schedule.
pub fn add(connection: Uuid, mut job: Job, cx: &mut App) {
    let connections = State::global(cx).connections.read(cx);
    let profile = connections.profile(connection);
    // Those are known only to this window.
    let is_saved = |id| {
        connections.base(id) == id
            && !connections.is_temporary(id)
            && connections.profile(id).is_some()
    };
    let other = job.other().map(|other| other.connection);
    if !is_saved(connection) || !other.is_none_or(is_saved) {
        return notices::error(
            "This connection isn't saved",
            "A job can only use a connection from the list. Save one to this database first.",
            cx,
        );
    }
    if let Job::Import(import) = &mut job
        && let Some(new) = &mut import.create
    {
        // Only the first run finds no table.
        new.if_missing = true;
        // The dialog has no choice for new tables. All later runs would fail
        // at rows that the first one added.
        if import.mode == ImportMode::Insert && !new.primary_key.is_empty() {
            let key = new.primary_key.clone();
            import.mode = ImportMode::Update { key };
        }
    }
    let mut step = Step {
        id: Uuid::new_v4(),
        connection,
        connection_name: profile.map_or(String::new(), |profile| profile.name.clone()),
        job,
        keep: None,
        agreed: None,
    };
    if let Some(target) = step
        .target()
        .and_then(|target| with_date(target, &ui::today()))
    {
        step.set_target(target);
    }
    if let Some(window) = shell::window(cx) {
        // A click is still using the window.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| editor::show_new(Some(step), window, cx));
        });
    }
}

/// The name that a dialog proposed has the date of today. Each run gets its
/// own.
fn with_date(path: &Path, today: &str) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    (!today.is_empty() && name.contains(today))
        .then(|| path.with_file_name(name.replace(today, "{date}")))
}

/// For whoever needs a window from a menu.
fn new_job(window: &mut Window, cx: &mut App) {
    editor::show_new(None, window, cx);
}

#[cfg(test)]
mod tests;
