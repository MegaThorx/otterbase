//! Messages for the user that belong to no particular view.

use std::{collections::VecDeque, rc::Rc, time::SystemTime};

use gpui_kit::{App, Context, EventEmitter, SharedString, Window};
use otterbase_store::Reply;
use uuid::Uuid;

use super::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Error,
}

#[derive(Clone)]
pub struct Notice {
    pub level: Level,
    pub title: SharedString,
    /// Must not hold a password.
    pub message: SharedString,
    pub at: SystemTime,
    /// The connection or transfer whose trouble it is about. Once that is
    /// `Over`, the notice has nothing left to say.
    pub trouble_of: Option<Uuid>,
    /// Lets the user do it once more, differently.
    pub again: Option<Again>,
}

/// Opens a dialog again, with everything as the user had it.
pub type Again = Rc<dyn Fn(&mut Window, &mut App)>;

/// The oldest go first.
const KEPT: usize = 50;

/// The window shows each notice it emits.
#[derive(Default)]
pub struct Notices {
    recent: VecDeque<Notice>,
    last_store_error: Option<String>,
}

impl EventEmitter<Notice> for Notices {}

/// The trouble of this connection or transfer has ended.
pub struct Over(pub Uuid);

impl EventEmitter<Over> for Notices {}

pub fn info(title: impl Into<SharedString>, message: impl Into<SharedString>, cx: &mut App) {
    show(Level::Info, title.into(), message.into(), cx);
}

pub fn error(title: impl Into<SharedString>, message: impl Into<SharedString>, cx: &mut App) {
    show(Level::Error, title.into(), message.into(), cx);
}

/// An error that is over as soon as this connection is open.
pub fn trouble(
    connection: Uuid,
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
    cx: &mut App,
) {
    let notice = Notice::new(Level::Error, title.into(), message.into());
    let trouble_of = Some(connection);
    tell(
        Notice {
            trouble_of,
            ..notice
        },
        cx,
    );
}

/// Takes away what is still shown about the trouble of this.
pub fn over(trouble_of: Uuid, cx: &mut App) {
    let notices = State::global(cx).notices.clone();
    notices.update(cx, |_, cx| cx.emit(Over(trouble_of)));
}

/// An error, and a way to do the same once more.
pub fn error_again(
    trouble_of: Uuid,
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
    again: Option<Again>,
    cx: &mut App,
) {
    let notice = Notice::new(Level::Error, title.into(), message.into());
    let trouble_of = Some(trouble_of);
    tell(
        Notice {
            trouble_of,
            again,
            ..notice
        },
        cx,
    );
}

fn show(level: Level, title: SharedString, message: SharedString, cx: &mut App) {
    tell(Notice::new(level, title, message), cx);
}

fn tell(notice: Notice, cx: &mut App) {
    let notices = State::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.tell(notice, cx));
}

impl Notice {
    fn new(level: Level, title: SharedString, message: SharedString) -> Self {
        Self {
            level,
            title,
            message,
            at: SystemTime::now(),
            trouble_of: None,
            again: None,
        }
    }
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
    /// The latest ones, the newest first, for whoever missed one.
    pub fn recent(&self) -> impl Iterator<Item = &Notice> {
        self.recent.iter().rev()
    }

    fn tell(&mut self, notice: Notice, cx: &mut Context<Self>) {
        if self.recent.len() == KEPT {
            self.recent.pop_front();
        }
        self.recent.push_back(notice.clone());
        cx.emit(notice);
    }

    /// A full disk fails every write, so the same error is only shown once.
    fn store_failed(&mut self, error: String, cx: &mut Context<Self>) {
        if self.last_store_error.as_ref() != Some(&error) {
            let title = "Your work can't be saved".into();
            let notice = Notice::new(Level::Error, title, error.clone().into());
            self.tell(notice, cx);
            self.last_store_error = Some(error);
        }
    }
}
