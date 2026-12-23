//! The tab with all settings, built from what the features registered.

use gpui_kit::{
    assets::IconName,
    component::setting::{SettingGroup, SettingPage, Settings},
    prelude::*,
    *,
};

use crate::{
    registry::{Command, Document, DocumentEvent, Menu, Registry, Saved},
    shell,
    state::settings::SettingValues,
};

pub fn register(registry: &mut Registry) {
    registry.document::<SettingsTab>();
    registry.command(
        Command::new(
            "settings.open",
            "Settings",
            shell::show_single::<SettingsTab>,
        )
        .menu(Menu::File, "2 settings")
        .shortcut("secondary-,"),
    );
}

struct SettingsTab {
    focus_handle: FocusHandle,
    _changes: Subscription,
}

impl EventEmitter<DocumentEvent> for SettingsTab {}

impl Document for SettingsTab {
    const KIND: &'static str = "settings";

    fn open(_: Saved, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            _changes: cx.observe_global::<SettingValues>(|_, cx| cx.notify()),
        }
    }

    fn save(&self, _: &App) -> Saved {
        Saved::default()
    }

    fn title(&self, _: &App) -> SharedString {
        "Settings".into()
    }

    fn icon(&self) -> IconName {
        IconName::Settings
    }
}

impl Focusable for SettingsTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = &Registry::global(cx).settings;
        let mut names: Vec<_> = rows.iter().map(|row| row.page).collect();
        names.sort_by_key(|name| (*name != "General", *name));
        names.dedup();
        let pages = names.into_iter().map(|name| {
            let items = rows.iter().filter(|row| row.page == name);
            let group = SettingGroup::new().items(items.map(|row| (row.item)(cx)));
            SettingPage::new(name).group(group)
        });
        div()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(Settings::new("settings").pages(pages))
    }
}
