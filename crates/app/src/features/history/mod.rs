//! Keeps the statements the user ran, and shows them in a panel.

mod log;
mod panel;

use gpui_kit::{
    App, BorrowAppContext as _, Global, Window, component::setting::NumberFieldOptions,
};
use otterbase_core::Origin;

pub use self::panel::History;
use self::panel::View;
use crate::{
    registry::{Command, Menu, Registry, Setting, SettingRow, number},
    shell,
    state::{State, notices},
};

static LIMIT: Setting<u32> = Setting::new("history.limit", 10_000);

pub fn register(registry: &mut Registry) {
    registry.tool::<History>();
    // What the other two were called when they had places of their own.
    registry.command(
        Command::new("statement_log", "Statement log", |window, cx| {
            show(View::Everything, window, cx);
        })
        .menu(Menu::View, "1 tools"),
    );
    registry.command(
        Command::new("notices.show", "Recent notices", |window, cx| {
            show(View::Notices, window, cx);
        })
        .menu(Menu::View, "2 panels"),
    );
    registry.setting(SettingRow::new("Queries", |_| {
        number(
            &LIMIT,
            "Statements to keep in the history",
            "The oldest are deleted first. 0 keeps none.",
            NumberFieldOptions {
                min: 0.,
                max: 1_000_000.,
                step: 1000.,
            },
        )
    }));
    registry.on_start(|_, cx| {
        cx.set_global(Changes::default());
        trim(cx);
        let entries = State::global(cx).core.log().subscribe();
        // Gone when the app closes, unlike the statements still on their way.
        let jobs = State::global(cx).jobs.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(entry) = entries.recv().await {
                if entry.origin == Origin::User {
                    let _ = jobs.update(cx, |_, cx| {
                        let reply = State::global(cx).store.history().add(&entry);
                        notices::report(reply, cx);
                        trim(cx);
                        changed(cx);
                    });
                }
            }
        })
        .detach();
    });
}

fn show(view: View, window: &mut Window, cx: &mut App) {
    shell::show_tool::<History>(window, cx);
    if let Some(history) = shell::tool::<History>(cx) {
        history.update(cx, |history, cx| history.show(view, cx));
    }
    shell::focus_tool::<History>(window, cx);
}

fn trim(cx: &mut App) {
    let reply = State::global(cx).store.history().trim(LIMIT.get(cx));
    notices::report(reply, cx);
}

/// Counts the changes, for the panel to observe. The store answers in the
/// order it is asked, so reading after a change sees it.
#[derive(Default)]
struct Changes(u64);

impl Global for Changes {}

fn changed(cx: &mut App) {
    cx.update_global::<Changes, _>(|changes, _| changes.0 += 1);
}
