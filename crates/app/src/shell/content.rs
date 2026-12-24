use std::rc::Rc;

use gpui_kit::{
    AnyView, App, Entity, FocusHandle, Focusable, SharedString, Subscription, Window,
    assets::IconName,
};
use uuid::Uuid;

use crate::registry::{Document, DocumentEvent, Saved};

/// A document of any type.
#[derive(Clone)]
pub struct Content(Rc<dyn AnyDocument>);

type OnChange = Box<dyn Fn(&mut App)>;

trait AnyDocument {
    fn kind(&self) -> &'static str;
    fn view(&self) -> AnyView;
    fn save(&self, cx: &App) -> Saved;
    fn copy(&self, cx: &App) -> Saved;
    fn title(&self, cx: &App) -> SharedString;
    fn icon(&self, cx: &App) -> IconName;
    fn closing(&self, cx: &App) -> Option<SharedString>;
    fn is_kept(&self, cx: &App) -> bool;
    fn interrupted(&self, cx: &App) -> Option<SharedString>;
    fn connection(&self, cx: &App) -> Option<Uuid>;
    fn focus_handle(&self, cx: &App) -> FocusHandle;
    fn on_change(&self, cx: &mut App, changed: OnChange) -> Subscription;
}

impl<T: Document> AnyDocument for Entity<T> {
    fn kind(&self) -> &'static str {
        T::KIND
    }

    fn view(&self) -> AnyView {
        self.clone().into()
    }

    fn save(&self, cx: &App) -> Saved {
        self.read(cx).save(cx)
    }

    fn copy(&self, cx: &App) -> Saved {
        self.read(cx).copy(cx)
    }

    fn title(&self, cx: &App) -> SharedString {
        self.read(cx).title(cx)
    }

    fn icon(&self, cx: &App) -> IconName {
        self.read(cx).icon()
    }

    fn closing(&self, cx: &App) -> Option<SharedString> {
        self.read(cx).closing(cx)
    }

    fn is_kept(&self, cx: &App) -> bool {
        self.read(cx).is_kept(cx)
    }

    fn interrupted(&self, cx: &App) -> Option<SharedString> {
        self.read(cx).interrupted(cx)
    }

    fn connection(&self, cx: &App) -> Option<Uuid> {
        self.read(cx).connection()
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        Focusable::focus_handle(self, cx)
    }

    fn on_change(&self, cx: &mut App, changed: OnChange) -> Subscription {
        cx.subscribe(self, move |_, event, cx| match event {
            DocumentEvent::Changed => changed(cx),
        })
    }
}

impl Content {
    pub fn new<T: Document>(document: Entity<T>) -> Self {
        Self(Rc::new(document))
    }

    pub fn downcast<T: Document>(&self) -> Option<Entity<T>> {
        self.0.view().downcast().ok()
    }

    pub fn kind(&self) -> &'static str {
        self.0.kind()
    }

    pub fn view(&self) -> AnyView {
        self.0.view()
    }

    pub fn save(&self, cx: &App) -> Saved {
        self.0.save(cx)
    }

    pub fn copy(&self, cx: &App) -> Saved {
        self.0.copy(cx)
    }

    pub fn title(&self, cx: &App) -> SharedString {
        self.0.title(cx)
    }

    pub fn icon(&self, cx: &App) -> IconName {
        self.0.icon(cx)
    }

    pub fn closing(&self, cx: &App) -> Option<SharedString> {
        self.0.closing(cx)
    }

    pub fn interrupted(&self, cx: &App) -> Option<SharedString> {
        self.0.interrupted(cx)
    }

    pub fn is_kept(&self, cx: &App) -> bool {
        self.0.is_kept(cx)
    }

    pub fn connection(&self, cx: &App) -> Option<Uuid> {
        self.0.connection(cx)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        let handle = self.0.focus_handle(cx);
        window.focus(&handle, cx);
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.0.focus_handle(cx)
    }

    pub fn on_change(&self, cx: &mut App, changed: impl Fn(&mut App) + 'static) -> Subscription {
        self.0.on_change(cx, Box::new(changed))
    }
}
