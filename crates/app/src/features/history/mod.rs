//! Keeps the statements the user ran, and shows them in a panel.

mod panel;

use gpui_kit::{App, BorrowAppContext as _, Global, component::setting::NumberFieldOptions};
use otterbase_core::Origin;

use crate::{
    registry::{Registry, Setting, SettingRow, number},
    state::{State, notices},
};

static LIMIT: Setting<u32> = Setting::new("history.limit", 10_000);

pub fn register(registry: &mut Registry) {
    registry.tool::<panel::History>();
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
