use std::time::Duration;

use gpui_kit::{
    base::dock::{Panel as BasePanel, PanelEvent, PanelInfo, PanelState},
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{Panel, PanelControl},
        h_flex,
        menu::PopupMenu,
    },
    prelude::*,
    *,
};
use otterbase_core::ConnectionProfile;
use otterbase_store::StoredDocument;
use serde_json::json;
use uuid::Uuid;

use super::{Content, documents, groups};
use crate::{
    registry::{Registry, Saved},
    state::{State, notices},
    ui,
};

pub const PANEL: &str = "document";

/// How long typing has to pause before the text is saved.
const SAVE_AFTER: Duration = Duration::from_millis(400);

/// The frame around a document. It is what the dock sees.
pub struct DocumentTab {
    id: Uuid,
    /// `None` for a type this version doesn't have.
    content: Option<Content>,
    /// As it was last saved, or handed to us.
    saved: StoredDocument,
    focus_handle: FocusHandle,
    /// Waits for a pause. `Some` means there is something to save.
    saving: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DocumentTab {
    pub fn new(content: Content, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = stored(Uuid::new_v4(), &content, cx);
        let mut this = Self::with_content(Some(content), saved, window, cx);
        // Even an untouched tab should be there after a restart.
        this.save_soon(cx);
        this
    }

    pub fn restore(saved: StoredDocument, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let types = &Registry::global(cx).documents;
        let open = types.iter().find(|t| t.kind == saved.kind).map(|t| t.open);
        let content = open.map(|open| {
            let state = Saved {
                connection: saved.connection_id,
                state: saved.state.clone(),
                text: saved.text.clone(),
            };
            open(state, window, cx)
        });
        Self::with_content(content, saved, window, cx)
    }

    fn with_content(
        content: Option<Content>,
        saved: StoredDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(content) = &content {
            let this = cx.weak_entity();
            subscriptions.push(content.on_change(cx, move |cx| {
                let _ = this.update(cx, |this, cx| {
                    this.save_soon(cx);
                    cx.notify();
                });
            }));
            let handle = content.focus_handle(cx);
            subscriptions.push(cx.on_focus_in(&handle, window, |this, _, cx| {
                documents::activate(cx.entity(), this.content.as_ref(), cx);
            }));
        }
        Self {
            id: saved.id,
            content,
            saved,
            focus_handle: cx.focus_handle(),
            saving: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn content(&self) -> Option<&Content> {
        self.content.as_ref()
    }

    /// The connection it works on.
    fn profile<'a>(&self, cx: &'a App) -> Option<&'a ConnectionProfile> {
        let id = self.content.as_ref()?.connection(cx)?;
        State::global(cx).connections.read(cx).profile(id)
    }

    /// Whether nothing gets lost by closing.
    fn may_close(&self, cx: &App) -> bool {
        let content = self.content.as_ref();
        content.is_none_or(|content| content.closing(cx).is_none())
    }

    /// Whether all of it would be there again after a restart.
    fn is_kept(&self, cx: &App) -> bool {
        let content = self.content.as_ref();
        content.is_none_or(|content| content.is_kept(cx))
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        // Waiting anew each time would never save while somebody types on.
        if self.saving.is_some() {
            return;
        }
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| this.save_now(cx));
        }));
    }

    /// Saves whatever hasn't been saved yet.
    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        let (Some(_), Some(content)) = (self.saving.take(), &self.content) else {
            return;
        };
        self.saved = stored(self.id, content, cx);
        let documents = State::global(cx).store.documents();
        notices::report(documents.save(self.saved.clone()), cx);
    }
}

fn stored(id: Uuid, content: &Content, cx: &App) -> StoredDocument {
    let saved = content.save(cx);
    StoredDocument {
        id,
        kind: content.kind().into(),
        connection_id: saved.connection,
        state: saved.state,
        text: saved.text,
    }
}

impl EventEmitter<PanelEvent> for DocumentTab {}

impl Focusable for DocumentTab {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.content {
            Some(content) => content.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl BasePanel for DocumentTab {
    fn closable(&self, cx: &App) -> bool {
        self.may_close(cx)
    }

    fn panel_name(&self) -> &'static str {
        PANEL
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        // When a tab moves to another group, the one behind it comes to the
        // front, but the user goes on with the one that moved.
        if active && !documents::is_in_use(cx.entity_id(), window, cx) {
            documents::activate(cx.entity(), self.content.as_ref(), cx);
        }
    }

    fn on_removed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.saving = None;
        let documents = State::global(cx).store.documents();
        notices::report(documents.delete(self.id), cx);
        documents::closed(cx.entity(), window, cx);
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState {
            info: PanelInfo::panel(json!({ "id": self.id })),
            ..PanelState::new(PANEL)
        }
    }
}

/// The document a saved panel belongs to.
pub fn document_id(state: &PanelState) -> Option<Uuid> {
    match &state.info {
        PanelInfo::Panel(info) if state.panel_name == PANEL => info["id"].as_str()?.parse().ok(),
        _ => None,
    }
}

impl Panel for DocumentTab {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let profile = self.profile(cx);
        let color = profile.and_then(|profile| profile.color);
        let environment = profile.map(|profile| profile.environment);
        let (icon, title) = match &self.content {
            Some(content) => (content.icon(cx), content.title(cx)),
            None => (assets::IconName::FileQuestionMark, "Unknown".into()),
        };
        h_flex()
            .gap_1p5()
            .child(Icon::new(icon).xsmall())
            .child(div().max_w(px(220.)).truncate().child(title))
            .when(!self.is_kept(cx), |this| {
                this.child(
                    div()
                        .size_1p5()
                        .rounded_full()
                        .bg(cx.theme().warning)
                        .id("unsaved")
                        .aria_label("Not saved"),
                )
            })
            .children(color.map(|color| ui::color_dot(color, cx)))
            .children(environment.and_then(ui::environment_tag))
            // The dock's own button closes without asking.
            .when(!self.may_close(cx), |this| {
                this.child(
                    Button::new("close-tab")
                        .icon(assets::IconName::X)
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(|_, _, window, cx| {
                            cx.stop_propagation();
                            let tab = cx.entity();
                            // It is in use right now.
                            window.defer(cx, move |window, cx| {
                                documents::close(&tab, window, cx);
                            });
                        })),
                )
            })
    }

    fn dropdown_menu(
        &mut self,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let own = cx.entity_id().into();
        // This one is in use right now, so it can't be read like the others.
        let title = |id| match id == own {
            true => self.content.as_ref().map(|content| content.title(cx)),
            false => documents::by_panel(id, cx)?
                .read(cx)
                .content()
                .map(|content| content.title(cx)),
        };
        let menu = groups::tab_menu(&cx.entity(), menu, cx);
        groups::list_tabs(own, title, menu, cx)
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for DocumentTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.content {
            Some(content) => {
                // A line across the whole tab says where mistakes would hurt.
                let environment = self.profile(cx).map(|profile| profile.environment);
                let tint = environment.and_then(|e| ui::environment_tint(e, cx));
                div()
                    .size_full()
                    .when_some(tint, |this, tint| this.border_t_2().border_color(tint))
                    .child(content.view())
            }
            None => div()
                .size_full()
                .p_4()
                .track_focus(&self.focus_handle)
                .text_color(cx.theme().muted_foreground)
                .child("This version of Otterbase can't show this tab. Its contents are kept."),
        }
    }
}
