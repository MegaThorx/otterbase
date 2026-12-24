use std::{collections::HashMap, sync::Arc};

use gpui_kit::{
    App, AppContext as _, Entity, EntityId, EventEmitter, SharedString, Window,
    base::dock::{DockPlacement, InsertTarget, PanelId, PanelView},
    component::{WindowExt as _, button::ButtonVariant, dock::panel_handle},
};
use otterbase_store::StoredDocument;
use uuid::Uuid;

use super::{Content, document_tab::DocumentTab, groups};
use crate::{
    registry::{Document, Place, Registry, Saved},
    state::State,
};

/// The open tabs of the middle area.
#[derive(Default)]
pub struct Documents {
    tabs: Vec<Entity<DocumentTab>>,
    active: Option<Entity<DocumentTab>>,
    /// Tabs that were active before, the last one at the end.
    before: Vec<EntityId>,
    /// Read from the store, waiting for the layout to ask for them.
    pub(super) stored: HashMap<Uuid, StoredDocument>,
    /// Opened before the saved layout was there. `None` once it is.
    early: Option<Vec<Entity<DocumentTab>>>,
    /// The question of `may_quit` is on the screen.
    asks_to_quit: bool,
}

pub enum DocumentsEvent {
    /// A tab was opened, closed, or became the active one.
    Changed,
}

impl EventEmitter<DocumentsEvent> for Documents {}

impl Documents {
    pub(super) fn new() -> Self {
        Self {
            early: Some(Vec::new()),
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub(super) fn active_tab(&self) -> Option<Entity<DocumentTab>> {
        self.active.clone()
    }

    /// Whether the saved tabs are back.
    pub fn is_ready(&self) -> bool {
        self.early.is_none()
    }
}

/// Opens a new tab. It is shown right after the current event.
pub fn open<T: Document>(saved: Saved, window: &mut Window, cx: &mut App) -> Entity<T> {
    let document = cx.new(|cx| T::open(saved, window, cx));
    let content = Content::new(document.clone());
    let tab = cx.new(|cx| DocumentTab::new(content, window, cx));
    // Whoever calls this may be part of the dock, which can't change while
    // it is in use.
    window.defer(cx, move |window, cx| add_and_show(tab, window, cx));
    document
}

/// Opens a new tab to the right of the one the user works in, so that both can
/// be seen.
pub fn open_beside<T: Document>(saved: Saved, window: &mut Window, cx: &mut App) -> Entity<T> {
    let document = cx.new(|cx| T::open(saved, window, cx));
    let content = Content::new(document.clone());
    let tab = cx.new(|cx| DocumentTab::new(content, window, cx));
    window.defer(cx, move |window, cx| {
        add_and_show(tab.clone(), window, cx);
        window.defer(cx, move |window, cx| {
            groups::split(&tab, gpui_kit::component::Placement::Right, window, cx);
        });
    });
    document
}

fn add_and_show(tab: Entity<DocumentTab>, window: &mut Window, cx: &mut App) {
    let waits = super::documents(cx).update(cx, |documents, _| match &mut documents.early {
        Some(early) => {
            early.push(tab.clone());
            true
        }
        None => false,
    });
    if !waits {
        add(tab.clone(), window, cx);
        if let Some(content) = tab.read(cx).content().cloned() {
            content.focus(window, cx);
        }
    }
}

/// Another tab with the same contents, next to the original.
pub(super) fn copy(
    tab: &Entity<DocumentTab>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<DocumentTab>> {
    let content = tab.read(cx).content()?.clone();
    let types = &Registry::global(cx).documents;
    let open = types.iter().find(|t| t.kind == content.kind())?.open;
    let content = open(content.copy(cx), window, cx);
    let copy = cx.new(|cx| DocumentTab::new(content, window, cx));
    add(copy.clone(), window, cx);
    Some(copy)
}

pub(super) fn focus(tab: &Entity<DocumentTab>, window: &mut Window, cx: &mut App) {
    let content = tab.read(cx).content().cloned();
    if let Some(content) = &content {
        content.focus(window, cx);
    }
    // The focus only tells it with the next frame.
    activate(tab.clone(), content.as_ref(), cx);
}

/// Goes back to the tab in front, from a panel.
pub fn focus_active(window: &mut Window, cx: &mut App) {
    if let Some(tab) = super::documents(cx).read(cx).active_tab() {
        focus(&tab, window, cx);
    }
}

pub(super) fn by_panel(id: PanelId, cx: &App) -> Option<Entity<DocumentTab>> {
    let tabs = &super::documents(cx).read(cx).tabs;
    let mut tabs = tabs
        .iter()
        .filter(|tab| PanelId::from(tab.entity_id()) == id);
    tabs.next().cloned()
}

/// Puts a tab into the group of tabs that the user works in.
pub(super) fn add(tab: Entity<DocumentTab>, window: &mut Window, cx: &mut App) {
    track(&tab, cx);
    place(panel_handle(tab), window, cx);
}

/// From a side of the window to the middle again.
pub(super) fn bring_back(id: PanelId, window: &mut Window, cx: &mut App) {
    if let Some(view) = super::dock(cx).read(cx).panel(id).cloned() {
        place(view, window, cx);
    }
}

fn place(view: Arc<dyn PanelView>, window: &mut Window, cx: &mut App) {
    let (id, group) = (view.panel_id(cx), groups::active_group(cx));
    super::dock(cx).update(cx, |dock, cx| {
        dock.add_panel_view(view, DockPlacement::Center, None, window, cx);
        // The dock would take the first group.
        if let Some(node) = group {
            let target = InsertTarget::Tabs {
                node,
                ix: None,
                activate: true,
            };
            dock.move_panel(id, target, window, cx);
        }
    });
}

fn track(tab: &Entity<DocumentTab>, cx: &mut App) {
    super::documents(cx).update(cx, |documents, cx| {
        documents.tabs.push(tab.clone());
        cx.emit(DocumentsEvent::Changed);
    });
}

/// Called by the dock for each tab in a saved layout.
pub(super) fn restore(id: Option<Uuid>, window: &mut Window, cx: &mut App) -> Arc<dyn PanelView> {
    let stored = super::documents(cx).update(cx, |documents, _| documents.stored.remove(&id?));
    let stored = stored.unwrap_or_else(|| StoredDocument {
        id: id.unwrap_or_else(Uuid::new_v4),
        kind: String::new(),
        connection_id: None,
        state: serde_json::Value::Null,
        text: String::new(),
    });
    let tab = cx.new(|cx| DocumentTab::restore(stored, window, cx));
    track(&tab, cx);
    panel_handle(tab)
}

/// The saved tabs are back; the ones opened meanwhile can follow.
pub(super) fn ready(window: &mut Window, cx: &mut App) {
    let (stored, early) = super::documents(cx).update(cx, |documents, _| {
        let stored = std::mem::take(&mut documents.stored);
        (stored, documents.early.take().unwrap_or_default())
    });
    // A crash can leave tabs behind that the layout doesn't know yet.
    for stored in stored.into_values() {
        let tab = cx.new(|cx| DocumentTab::restore(stored, window, cx));
        add(tab, window, cx);
    }
    for tab in early {
        add(tab, window, cx);
    }
}

/// Whether the user works in another tab than this one, which is still on show.
pub(super) fn is_in_use(than: EntityId, window: &Window, cx: &App) -> bool {
    let documents = super::documents(cx).read(cx);
    let other = documents.active.as_ref();
    let other = other.filter(|tab| {
        tab.entity_id() != than && documents.tabs.contains(tab) && groups::is_shown(tab, cx)
    });
    let content = other.and_then(|tab| tab.read(cx).content());
    content.is_some_and(|content| content.focus_handle(cx).contains_focused(window, cx))
}

/// Called from inside `tab`, so it can't be read here.
pub(super) fn activate(tab: Entity<DocumentTab>, content: Option<&Content>, cx: &mut App) {
    let connection = content.and_then(|content| content.connection(cx));
    let changed = super::documents(cx).update(cx, |documents, cx| {
        let changed = documents.active.as_ref() != Some(&tab);
        if changed {
            documents.before.retain(|id| *id != tab.entity_id());
            documents.before.push(tab.entity_id());
            documents.active = Some(tab);
            cx.emit(DocumentsEvent::Changed);
        }
        changed
    });
    if let (true, Some(id)) = (changed, connection) {
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| connections.set_active(id, cx));
    }
}

pub(super) fn closed(tab: Entity<DocumentTab>, window: &mut Window, cx: &mut App) {
    super::documents(cx).update(cx, |documents, cx| {
        documents.tabs.retain(|other| *other != tab);
        documents.before.retain(|id| *id != tab.entity_id());
        if documents.active.as_ref() == Some(&tab) {
            documents.active = None;
        }
        cx.emit(DocumentsEvent::Changed);
    });
    // Back to the tab that was used before. The dock would show a neighbor, or
    // nothing if the group went with its last tab.
    window.defer(cx, |window, cx| {
        let documents = super::documents(cx).read(cx);
        if documents.active.is_some() {
            return;
        }
        let last = documents.before.last();
        let tab = documents
            .tabs
            .iter()
            .find(|tab| Some(&tab.entity_id()) == last);
        if let Some(tab) = tab {
            groups::show(tab.entity_id().into(), window, cx);
        }
    });
}

/// The document the user works in, if it is of this type.
pub fn active<T: Document>(cx: &App) -> Option<Entity<T>> {
    let documents = super::documents(cx);
    let tab = documents.read(cx).active.as_ref()?;
    tab.read(cx).content()?.downcast()
}

/// Tells one tab from another. `None` if there is no active one.
pub fn active_tab(cx: &App) -> Option<EntityId> {
    let documents = super::documents(cx).read(cx);
    documents.active.as_ref().map(Entity::entity_id)
}

pub(super) fn close_active(window: &mut Window, cx: &mut App) {
    let active = super::documents(cx).read(cx).active.clone();
    if let Some(tab) = active {
        close(&tab, window, cx);
    }
}

/// Closes a tab, after asking if something would get lost.
pub(super) fn close(tab: &Entity<DocumentTab>, window: &mut Window, cx: &mut App) {
    let lost = tab
        .read(cx)
        .content()
        .and_then(|content| content.closing(cx));
    let Some(lost) = lost else {
        return remove(tab.clone(), window, cx);
    };
    let tab = tab.clone();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let tab = tab.clone();
        alert
            .title("Close this tab?")
            .description(lost.clone())
            .ok_text("Close")
            .ok_variant(ButtonVariant::Danger)
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                remove(tab.clone(), window, cx);
                true
            })
    });
}

/// Closes it only if nothing gets lost.
pub(super) fn close_if_kept(tab: &Entity<DocumentTab>, window: &mut Window, cx: &mut App) {
    let content = tab.read(cx).content();
    if content.is_none_or(|content| content.closing(cx).is_none()) {
        remove(tab.clone(), window, cx);
    }
}

fn remove(tab: Entity<DocumentTab>, window: &mut Window, cx: &mut App) {
    super::dock(cx).update(cx, |dock, cx| dock.remove_panel(tab, window, cx));
}

/// What quitting would lose or interrupt, a sentence for each tab and job.
pub fn unkept(cx: &App) -> Vec<SharedString> {
    let tabs = super::documents(cx).read(cx).tabs.iter();
    let contents = tabs.filter_map(|tab| tab.read(cx).content());
    let lost = contents.filter_map(|content| match content.is_kept(cx) {
        true => content.interrupted(cx),
        false => content.closing(cx),
    });
    let jobs = State::global(cx).jobs.read(cx).running().iter();
    let jobs = jobs.filter(|job| job.asks);
    let jobs = jobs.map(|job| format!("“{}” is still running. It will be stopped.", job.title));
    lost.chain(jobs.map(Into::into)).collect()
}

/// Whether the app may quit right now. If not, the user is asked, and `quit`
/// runs once they agree.
pub(super) fn may_quit(quit: fn(&mut Window, &mut App), window: &mut Window, cx: &mut App) -> bool {
    let lost = unkept(cx);
    if lost.is_empty() {
        return true;
    }
    let documents = super::documents(cx);
    let asks = documents.update(cx, |documents, _| {
        std::mem::replace(&mut documents.asks_to_quit, true)
    });
    // The window can be closed again while the question is there.
    if asks && window.has_active_dialog(cx) {
        return false;
    }
    let text: SharedString = lost.join("\n").into();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let documents = documents.clone();
        alert
            .title("Quit Otterbase?")
            .description(text.clone())
            .ok_text("Quit")
            .ok_variant(ButtonVariant::Danger)
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                quit(window, cx);
                true
            })
            .on_close(move |_, _, cx| {
                documents.update(cx, |documents, _| documents.asks_to_quit = false);
            })
    });
    false
}

/// For commands that do something with the active tab.
pub(super) const WITH_TAB: Place = Place::new("With an open tab", has_active);

fn has_active(cx: &App) -> bool {
    super::documents(cx).read(cx).active.is_some()
}

pub(super) fn save_all(cx: &mut App) {
    let tabs = super::documents(cx).read(cx).tabs.clone();
    for tab in tabs {
        tab.update(cx, |tab, cx| tab.save_now(cx));
    }
}

/// The open documents of one type.
pub fn all<T: Document>(cx: &App) -> Vec<Entity<T>> {
    let documents = super::documents(cx);
    let tabs = documents.read(cx).tabs.iter();
    tabs.filter_map(|tab| tab.read(cx).content()?.downcast())
        .collect()
}

/// The first open document of this type that `matches`.
pub fn find<T: Document>(cx: &App, matches: impl Fn(&T) -> bool) -> Option<Entity<T>> {
    all::<T>(cx)
        .into_iter()
        .find(|document| matches(document.read(cx)))
}

/// What is in the open tabs.
pub fn contents(cx: &App) -> Vec<Content> {
    let tabs = super::documents(cx).read(cx).tabs.iter();
    tabs.filter_map(|tab| tab.read(cx).content().cloned())
        .collect()
}

/// Brings the tab of an open document to the front, after the current event.
pub fn show<T: Document>(document: &Entity<T>, window: &mut Window, cx: &mut App) {
    show_content(&Content::new(document.clone()), window, cx);
}

pub fn show_content(content: &Content, window: &mut Window, cx: &mut App) {
    let id = content.view().entity_id();
    let tabs = super::documents(cx).read(cx).tabs.iter();
    let mut tabs = tabs.filter(|tab| {
        let content = tab.read(cx).content();
        content.is_some_and(|content| content.view().entity_id() == id)
    });
    let Some(tab) = tabs.next().cloned() else {
        return;
    };
    window.defer(cx, move |window, cx| {
        super::dock(cx).update(cx, |dock, cx| {
            dock.select_panel(tab.entity_id().into(), window, cx);
        });
    });
}

/// Shows the open document of this type, or opens one. For types of which
/// there should be only one, such as the settings.
pub fn show_single<T: Document>(window: &mut Window, cx: &mut App) {
    match find::<T>(cx, |_| true) {
        Some(document) => show(&document, window, cx),
        None => drop(open::<T>(Saved::default(), window, cx)),
    }
}
