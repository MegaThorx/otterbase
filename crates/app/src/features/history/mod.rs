//! Keeps the statements the user ran.

use otterbase_core::Origin;

use crate::{
    registry::Registry,
    state::{State, notices},
};

pub fn register(registry: &mut Registry) {
    registry.on_start(|_, cx| {
        let entries = State::global(cx).core.log().subscribe();
        cx.spawn(async move |cx| {
            while let Ok(entry) = entries.recv().await {
                if entry.origin == Origin::User {
                    cx.update(|cx| {
                        let reply = State::global(cx).store.history().add(&entry);
                        notices::report(reply, cx);
                    });
                }
            }
        })
        .detach();
    });
}
