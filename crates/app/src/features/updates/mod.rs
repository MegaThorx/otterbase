//! Tells the user about a newer release, if they want to know. It only tells
//! and links: nothing is downloaded or installed.

#[cfg(test)]
mod tests;

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    assets::IconName,
    component::{Sizable as _, button::ButtonVariants as _, h_flex},
    prelude::*,
    *,
};
use otterbase_core::updates::{self, Version};

use crate::{
    registry::{Command, Registry, Setting, SettingRow, Side, StatusItem, switch},
    state::{notices, settings::SettingValues},
    ui::{self, size},
};

/// Off, as GitHub learns that somebody uses the app.
pub static ON: Setting<bool> = Setting::new("updates.check", false);
/// When GitHub was last asked, in seconds since 1970.
static CHECKED_AT: Setting<Option<u64>> = Setting::new("updates.checked_at", None);
/// The newest release that is known, so that it is still shown tomorrow.
static FOUND: Setting<Option<String>> = Setting::new("updates.found", None);
/// The one the user doesn't want to hear of again.
static DISMISSED: Setting<Option<String>> = Setting::new("updates.dismissed", None);

/// An app that stays open for days asks again without a restart.
const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);

pub fn register(registry: &mut Registry) {
    registry.setting(SettingRow::new("General", |_| {
        switch(
            &ON,
            "Check for updates",
            "Asks GitHub once a day whether there is a newer version, and tells you. GitHub then \
             sees your internet address and the version you have, but nothing else. Nothing is \
             downloaded.",
        )
    }));
    registry.command(Command::new(
        "updates.check",
        "Check for updates",
        |_, cx| {
            check_now(cx);
        },
    ));
    registry.status(StatusItem {
        id: "updates",
        side: Side::Right,
        render: status,
    });
    registry.on_start(|_, cx| {
        look(cx);
        // The user may switch it on, and then hears about it at once.
        cx.observe_global::<SettingValues>(look).detach();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                cx.update(look);
            }
        })
        .detach();
    });
}

/// Where the list of releases comes from: the text of the answer, or what
/// went wrong. It runs in the background. Tests put their own here.
#[derive(Clone)]
pub struct Source(pub Arc<dyn Fn() -> Result<String, String> + Send + Sync>);

impl Global for Source {}

/// A question is on its way, so there is no need for another.
#[derive(Default)]
struct Asking(bool);

impl Global for Asking {}

/// Tests never ask the network.
#[cfg(test)]
fn fetch() -> Result<String, String> {
    Err("Tests don't ask GitHub.".into())
}

#[cfg(not(test))]
fn fetch() -> Result<String, String> {
    // To try it in the real window without asking GitHub.
    #[cfg(feature = "driver")]
    if let Ok(address) = std::env::var("OTTERBASE_UPDATES_URL") {
        return updates::fetch(&address);
    }
    updates::fetch(updates::RELEASES)
}

/// Asks in the background for the newest release.
fn ask(cx: &App) -> Task<Result<Option<Version>, String>> {
    let source = cx.try_global::<Source>().cloned();
    cx.background_spawn(async move {
        let answer = match source {
            Some(source) => (source.0)(),
            None => fetch(),
        };
        updates::newest(&answer?)
    })
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// Asks if the user wants that and the last time is a day ago. Whatever
/// goes wrong is left alone until the next day.
fn look(cx: &mut App) {
    let is_asking = cx.default_global::<Asking>().0;
    if is_asking || !ON.get(cx) || !updates::is_due(CHECKED_AT.get(cx), now()) {
        return;
    }
    cx.global_mut::<Asking>().0 = true;
    // Before the answer, so that a failure isn't tried again at every start.
    CHECKED_AT.set(Some(now()), cx);
    let answer = ask(cx);
    cx.spawn(async move |cx| {
        let answer = answer.await;
        cx.update(|cx| {
            cx.global_mut::<Asking>().0 = false;
            if let Ok(Some(newest)) = answer {
                found(&newest, cx);
            }
        });
    })
    .detach();
}

/// Asks because the user said so, and always answers.
fn check_now(cx: &mut App) {
    let answer = ask(cx);
    cx.spawn(async move |cx| {
        let answer = answer.await;
        cx.update(|cx| {
            let current = Version::current();
            match answer {
                Ok(Some(newest)) if newest > current => {
                    // The user asked, so it is shown once more.
                    DISMISSED.set(None, cx);
                    found(&newest, cx);
                    notices::info(
                        format!("Otterbase {newest} is out"),
                        format!(
                            "You have {current}. The link to it is at the bottom of the window."
                        ),
                        cx,
                    );
                }
                Ok(_) => notices::info(
                    "You have the newest version",
                    format!("Otterbase {current}"),
                    cx,
                ),
                Err(error) => notices::error("Updates can't be checked", error, cx),
            }
        });
    })
    .detach();
}

fn found(newest: &Version, cx: &mut App) {
    let newest = Some(newest.to_string());
    if FOUND.get(cx) != newest {
        FOUND.set(newest, cx);
    }
    // The water doesn't follow the settings by itself.
    cx.refresh_windows();
}

/// The release to tell the user about, if there is one.
fn news(cx: &App) -> Option<Version> {
    let found = Version::parse(&FOUND.get(cx)?)?;
    let dismissed = DISMISSED.get(cx).and_then(|text| Version::parse(&text));
    let is_news = found > Version::current() && dismissed.is_none_or(|old| found > old);
    is_news.then_some(found)
}

/// Says which version is out. A click shows its page in the browser, and the
/// cross next to it hides it until there is another one.
fn status(_: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let newest = news(cx)?;
    let (page, hidden) = (newest.page(), newest.to_string());
    let open = ui::button("update")
        .xsmall()
        .ghost()
        .icon(IconName::ExternalLink)
        .label(format!("Otterbase {newest} is out"))
        .tooltip("Show what is new, in the browser")
        .on_click(move |_, _, cx| cx.open_url(&page));
    let hide = ui::button("hide-update")
        .xsmall()
        .ghost()
        .icon(IconName::X)
        .accessibility_label("Hide this version")
        .tooltip("Hide this version")
        .on_click(move |_, _, cx| {
            DISMISSED.set(Some(hidden.clone()), cx);
            cx.refresh_windows();
        });
    let row = h_flex().gap(size(2.)).child(open).child(hide);
    Some(row.into_any_element())
}
