//! Messages for the user that belong to no particular view.

use gpui_kit::{App, Context, EventEmitter, SharedString};
use otterbase_store::Reply;

use super::State;

#[allow(dead_code, reason = "nothing has good news to tell yet")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub level: Level,
    pub title: SharedString,
    /// Must not hold a password.
    pub message: SharedString,
}

/// The window shows each notice it emits.
#[derive(Default)]
pub struct Notices {
    last_store_error: Option<String>,
}

impl EventEmitter<Notice> for Notices {}

#[allow(dead_code, reason = "nothing has good news to tell yet")]
pub fn info(title: impl Into<SharedString>, message: impl Into<SharedString>, cx: &mut App) {
    show(Level::Info, title.into(), message.into(), cx);
}

pub fn error(title: impl Into<SharedString>, message: impl Into<SharedString>, cx: &mut App) {
    show(Level::Error, title.into(), message.into(), cx);
}

fn show(level: Level, title: SharedString, message: SharedString, cx: &mut App) {
    let notice = Notice {
        level,
        title,
        message,
    };
    let notices = State::global(cx).notices.clone();
    notices.update(cx, |_, cx| cx.emit(notice));
}

/// Waits for something to be saved, and tells the user if that fails.
pub fn report<T: 'static>(reply: Reply<T>, cx: &mut App) {
    // The app may be gone before the answer comes.
    let notices = State::global(cx).notices.downgrade();
    cx.spawn(async move |cx| {
        let result = reply.recv().await;
        let _ = notices.update(cx, |notices, cx| match result {
            Ok(_) => notices.last_store_error = None,
            Err(error) => notices.store_failed(error.to_string(), cx),
        });
    })
    .detach();
}

impl Notices {
    /// A full disk fails every write, so the same error is only shown once.
    fn store_failed(&mut self, error: String, cx: &mut Context<Self>) {
        if self.last_store_error.as_ref() != Some(&error) {
            cx.emit(Notice {
                level: Level::Error,
                title: "Your work can't be saved".into(),
                message: error.clone().into(),
            });
            self.last_store_error = Some(error);
        }
    }
}
