//! Tells the user at the next start that Otterbase closed unexpectedly, and
//! shows where the reports are. `crate::crash` writes them.

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use gpui_kit::{
    component::{
        Sizable as _, WindowExt as _,
        button::ButtonVariants as _,
        h_flex,
        notification::{Notification, NotificationType},
    },
    prelude::*,
    *,
};
use otterbase_core::private;

use crate::{
    crash::{self, Found},
    registry::{Command, Registry},
    state::{notices, settings},
    ui::{self, ActiveLook as _},
};

/// The name of the latest report the user was told about.
const TOLD: &str = "crash.told";

/// Where the reports are. Without it, as in tests, nothing is looked for.
struct Folder(Option<PathBuf>);

impl Global for Folder {}

/// Call it before the window opens.
pub fn look_in(folder: Option<PathBuf>, cx: &mut App) {
    cx.set_global(Folder(folder));
}

fn folder(cx: &App) -> Option<PathBuf> {
    cx.try_global::<Folder>()?.0.clone()
}

pub fn register(registry: &mut Registry) {
    registry.command(Command::new(
        "crash.show",
        "Show crash reports",
        show_folder,
    ));
    registry.on_start(check);
}

/// Looks for a report that the user hasn't heard of.
fn check(window: &mut Window, cx: &mut App) {
    let Some(folder) = folder(cx) else {
        return;
    };
    let told = settings::get::<String>(TOLD, cx);
    let found = cx.background_spawn(async move { crash::newest_after(&folder, told.as_deref()) });
    window
        .spawn(cx, async move |cx| {
            let Some(found) = found.await else {
                return;
            };
            let _ = cx.update(|window, cx| {
                // Once is enough, whatever the user does with it.
                settings::set(TOLD, Some(found.name.clone()), cx);
                tell(found, window, cx);
            });
        })
        .detach();
}

fn tell(found: Found, window: &mut Window, cx: &mut App) {
    let card = Notification::new()
        .id::<Found>()
        .with_type(NotificationType::Warning)
        .title("Otterbase closed unexpectedly last time")
        .message(
            "A report was saved on this computer. Nothing is sent. To help fix it, add the \
             details to an issue.",
        )
        .autohide(false)
        .content(move |_, _, cx| actions(&found, cx).into_any_element());
    window.push_notification(card, cx);
}

fn actions(found: &Found, cx: &App) -> impl IntoElement + use<> {
    let (text, path) = (found.text.clone(), found.path.clone());
    // A card has the color of a button, so these are darker.
    let dark = cx.look().window;
    h_flex()
        .flex_wrap()
        .gap_2()
        .pt_2()
        .child(
            ui::button("crash-copy")
                .small()
                .bg(dark)
                .label("Copy details")
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    notices::info("The details are on the clipboard", "", cx);
                }),
        )
        .child(
            ui::button("crash-file")
                .small()
                .bg(dark)
                .label("Show in folder")
                .on_click(move |_, _, cx| cx.reveal_path(&path)),
        )
        .child(
            ui::button("crash-issues")
                .small()
                .link()
                .label("Report an issue")
                .on_click(|_, _, cx| cx.open_url(crash::ISSUES)),
        )
}

/// Opens the folder of the reports, which is made if no report was.
fn show_folder(_: &mut Window, cx: &mut App) {
    let Some(folder) = folder(cx) else {
        return notices::info("Crash reports aren't kept in this run", "", cx);
    };
    let made = cx.background_spawn({
        let folder = folder.clone();
        async move { private::make_folder(&folder) }
    });
    cx.spawn(async move |cx| {
        let made = made.await;
        cx.update(|cx| match made {
            Ok(()) => cx.open_with_system(&folder),
            Err(error) => {
                let title = "The folder of the crash reports can't be opened";
                notices::error(title, error.to_string(), cx);
            }
        });
    })
    .detach();
}
