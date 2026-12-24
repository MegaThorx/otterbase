use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, Focusable, Render, SharedString, Window,
    assets::IconName,
};
use serde_json::Value;
use uuid::Uuid;

use crate::shell::Content;

/// What is shown in a tab of the middle area: an editor, a table, a diagram.
///
/// The frame around it takes care of the tab, of saving it while the user
/// works, and of bringing it back after a restart.
pub trait Document: Render + Focusable + EventEmitter<DocumentEvent> + Sized {
    /// Never changes, because saved tabs refer to it.
    const KIND: &'static str;

    /// Makes a new one, or one that comes back. [`Saved::default`] has to
    /// give something sensible, and so does a state an older version wrote.
    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self;

    /// Must be cheap; it is called while typing pauses.
    fn save(&self, cx: &App) -> Saved;

    /// What a second tab with the same contents starts with, when the user
    /// splits the only tab of a group.
    fn copy(&self, cx: &App) -> Saved {
        self.save(cx)
    }

    fn title(&self, cx: &App) -> SharedString;

    fn icon(&self) -> IconName;

    /// What gets lost if its tab is closed now, in a sentence. The user is
    /// asked first.
    fn closing(&self, _: &App) -> Option<SharedString> {
        None
    }

    /// Whether all of it comes back after a restart. If not, quitting asks as
    /// closing does.
    fn is_kept(&self, _: &App) -> bool {
        true
    }

    /// What quitting would interrupt, in a sentence, though nothing of the tab
    /// itself is lost.
    fn interrupted(&self, _: &App) -> Option<SharedString> {
        None
    }

    /// The connection it works with, which becomes the active one.
    fn connection(&self) -> Option<Uuid> {
        None
    }
}

/// Everything a document needs to come back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Saved {
    pub connection: Option<Uuid>,
    /// Never put a password or a URL in here.
    pub state: Value,
    /// Text the user typed, kept apart so that it survives even if `state`
    /// can't be read.
    pub text: String,
}

pub enum DocumentEvent {
    /// The title or anything in [`Document::save`] is different now.
    Changed,
}

/// Opens a saved tab of some type.
type Open = fn(Saved, &mut Window, &mut App) -> Content;

#[derive(Clone, Copy)]
pub struct DocumentType {
    pub kind: &'static str,
    pub open: Open,
}

impl DocumentType {
    pub(super) fn of<T: Document>() -> Self {
        Self {
            kind: T::KIND,
            open: |saved, window, cx| {
                let document: Entity<T> = cx.new(|cx| T::open(saved, window, cx));
                Content::new(document)
            },
        }
    }
}
