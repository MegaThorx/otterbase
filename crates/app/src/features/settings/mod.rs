//! The tab with all settings, built from what the features registered.

use gpui_kit::{
    assets::IconName,
    component::{
        group_box::GroupBoxVariant,
        setting::{SettingGroup, SettingItem, SettingPage, Settings},
    },
    prelude::*,
    *,
};

use crate::{
    features::shortcuts::Shortcuts,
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
    shortcuts: Entity<Shortcuts>,
    focus_handle: FocusHandle,
    _changes: Subscription,
}

impl EventEmitter<DocumentEvent> for SettingsTab {}

impl Document for SettingsTab {
    const KIND: &'static str = "settings";

    fn open(_: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            shortcuts: cx.new(|cx| Shortcuts::page(window, cx)),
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
        names.sort_by_key(|name| (place(name), *name));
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
            SettingPage::new(title(name))
                .icon(icon(name))
                .header_style(&heading())
                .groups(groups)
        });
        let shortcuts = self.shortcuts.clone();
        let titles = Registry::global(cx).commands.iter().map(|c| c.title);
        let keys = SettingItem::render(move |_, _, _| shortcuts.clone()).keywords(titles);
        let keys = SettingPage::new("Keyboard shortcuts")
            .icon(IconName::Keyboard)
            .header_style(&heading())
            .group(
                SettingGroup::new()
                    .variant(GroupBoxVariant::Normal)
                    .item(keys),
            );
        let settings = Settings::new("settings")
            .sidebar_width(size(220.).to_pixels(window.rem_size()))
            .sidebar_style(&StyleRefinement::default().bg(look.sheet))
            .with_group_variant(GroupBoxVariant::Fill)
            .pages(pages)
            .page(keys);
        div()
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(look.sheet)
            .child(settings)
    }
}

/// Those that are changed most come first. Unknown ones are at the end.
const ORDER: [&str; 9] = [
    "Appearance",
    "General",
    "Queries",
    "Checks",
    "Search in tables",
    "Map",
    "Terminal",
    "Administration",
    "Mail",
];

fn place(page: &str) -> usize {
    let place = ORDER.iter().position(|name| *name == page);
    place.unwrap_or(ORDER.len())
}

/// What a page is called if its short name says too little.
fn title(page: &'static str) -> &'static str {
    match page {
        "Mail" => "Mail for jobs",
        _ => page,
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

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use otterbase_store::Store;

    use crate::{registry::commands, tests::TestApp};

    #[gpui_kit::test]
    fn the_keys_are_a_page(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        app.update(|window, cx| commands::run("settings.open", window, cx));
        app.pass(std::time::Duration::from_millis(50));
        app.click_label_in("settings", "Mail for jobs");
        app.click_label_in("settings", "Keyboard shortcuts");
        // Its own search, and the keys of a command.
        app.click_label("Search commands");
        app.input("comment");
        app.pass(std::time::Duration::from_millis(50));
        app.click_label("Change: Comment or uncomment lines");
    }
}
