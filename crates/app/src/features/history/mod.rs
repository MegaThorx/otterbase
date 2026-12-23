//! Keeps the statements the user ran.

use otterbase_core::Origin;

use crate::{
    registry::Registry,
    state::{State, notices},
};

pub fn register(registry: &mut Registry) {
    registry.on_start(|_, cx| {
        let entries = State::global(cx).core.log().subscribe();
        // Gone when the app closes, unlike the statements still on their way.
        let jobs = State::global(cx).jobs.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(entry) = entries.recv().await {
                if entry.origin == Origin::User {
                    let _ = jobs.update(cx, |_, cx| {
                        let reply = State::global(cx).store.history().add(&entry);
                        notices::report(reply, cx);
                    });
                }
            }
        })
        .detach();
    });
}
