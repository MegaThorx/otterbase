//! The tab with all settings, built from what the features registered.

use gpui_kit::{
    assets::IconName,
    component::{
        group_box::GroupBoxVariant,
        setting::{SettingGroup, SettingPage, Settings},
    },
    prelude::*,
    *,
};

use crate::{
    registry::{Command, Document, DocumentEvent, Menu, Registry, Saved, SettingRow},
    shell,
    state::settings::SettingValues,
    ui::{ActiveLook as _, Letters as _, size},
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = &Registry::global(cx).settings;
        let mut names: Vec<_> = rows.iter().map(|row| row.page).collect();
        names.sort_by_key(|name| (*name != "General", *name));
        names.dedup();
        let look = *cx.look();
        let pages = names.into_iter().map(|name| {
            let rows = rows.iter().filter(|row| row.page == name);
            let (apart, lines): (Vec<&SettingRow>, Vec<_>) =
                rows.partition(|row| row.heading.is_some());
            let apart = apart.into_iter().map(|row| {
                let group = SettingGroup::new().variant(GroupBoxVariant::Normal);
                group
                    .title(row.heading.unwrap_or_default())
                    .item((row.item)(cx))
            });
            let mut groups: Vec<_> = apart.collect();
            if !lines.is_empty() {
                let items = lines.into_iter().map(|row| (row.item)(cx));
                groups.push(SettingGroup::new().items(items));
            }
            SettingPage::new(name)
                .icon(icon(name))
                .header_style(&heading())
                .groups(groups)
        });
        let settings = Settings::new("settings")
            .sidebar_width(size(220.).to_pixels(window.rem_size()))
            .with_group_variant(GroupBoxVariant::Fill)
            .pages(pages);
        div()
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(look.sheet)
            .child(settings)
    }
}

/// The name of the page above it.
fn heading() -> StyleRefinement {
    let mut style = StyleRefinement::default();
    style = style.page_title().border_0().pt(size(20.)).pb(size(4.));
    style
}

fn icon(page: &str) -> IconName {
    match page {
        "Administration" => IconName::Server,
        "Appearance" => IconName::Eye,
        "Checks" => IconName::TriangleAlert,
        "Mail" => IconName::Mail,
        "Map" => IconName::Map,
        "Queries" => IconName::Play,
        "Search in tables" => IconName::Search,
        "Terminal" => IconName::SquareTerminal,
        _ => IconName::Settings,
    }
}
