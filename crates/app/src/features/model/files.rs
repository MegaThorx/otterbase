//! Models as files.

use std::path::PathBuf;

use gpui_kit::{
    component::{WindowExt as _, button::ButtonVariant},
    prelude::*,
    *,
};
use otterbase_core::model::Model;

use super::document::{Kept, ModelDocument};
use crate::{features::query::files, registry::Saved, shell, state::notices};

const EXTENSION: &str = ".model.json";

/// The name of a file as a name for the model in it.
pub fn plain_name(file: &str) -> &str {
    let name = file.strip_suffix(EXTENSION);
    name.or_else(|| file.strip_suffix(".json")).unwrap_or(file)
}

pub fn choose(window: &mut Window, cx: &mut App) {
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Open".into()),
    });
    window
        .spawn(cx, async move |cx| {
            let chosen = chosen.await;
            let _ = cx.update(|window, cx| match chosen {
                Ok(Ok(Some(paths))) => {
                    for path in paths {
                        open(path, window, cx);
                    }
                }
                Ok(Err(error)) => {
                    notices::error("The file dialog can't be shown", error.to_string(), cx);
                }
                _ => {}
            });
        })
        .detach();
}

/// Shows the model of a file, in the tab it already has if there is one.
pub fn open(path: PathBuf, window: &mut Window, cx: &mut App) {
    let known = shell::find::<ModelDocument>(cx, |tab| {
        tab.file.as_ref().is_some_and(|file| file.path == path)
    });
    if let Some(tab) = known {
        return shell::show(&tab, window, cx);
    }
    window
        .spawn(cx, async move |cx| {
            let from = path.clone();
            let read = cx.background_spawn(async move {
                let text = files::read(&from)?;
                Model::from_text(&text)?;
                Ok::<_, String>(text)
            });
            let read = read.await;
            let _ = cx.update(|window, cx| match read {
                Ok(text) => {
                    let link = files::FileLink {
                        path,
                        hash: files::hash(&text),
                    };
                    let kept = Kept {
                        file: Some(link),
                        ..Kept::default()
                    };
                    let saved = Saved {
                        connection: None,
                        state: serde_json::to_value(kept).unwrap_or_default(),
                        text,
                    };
                    let _: Entity<ModelDocument> = shell::open(saved, window, cx);
                }
                Err(error) => notices::error("The model wasn't opened", error, cx),
            });
        })
        .detach();
}

impl ModelDocument {
    /// Saves to its file, or asks for one.
    pub fn save_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.file.clone() else {
            return self.save_file_as(window, cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let path = link.path.clone();
            let changed = cx.background_spawn(async move { files::changed_meanwhile(&link) });
            let changed = changed.await;
            let _ = this.update_in(cx, |this, window, cx| match changed {
                true => this.confirm_overwrite(path, window, cx),
                false => this.write_file(path, cx),
            });
        })
        .detach();
    }

    fn confirm_overwrite(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, path) = (this.clone(), path.clone());
            alert
                .title("Replace the file?")
                .description(format!(
                    "{} was changed by another program since you opened it.",
                    path.display()
                ))
                .ok_text("Replace")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let path = path.clone();
                    let _ = this.update(cx, |this, cx| this.write_file(path, cx));
                    true
                })
        });
    }

    pub fn save_file_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.file.as_ref().and_then(|file| file.path.parent());
        let folder = old.map(ToOwned::to_owned).or_else(std::env::home_dir);
        let name = self.plain_title().replace(['/', '\\', ':'], "_");
        let name = format!("{name}{EXTENSION}");
        let chosen = cx.prompt_for_new_path(&folder.unwrap_or_default(), Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let _ = this.update(cx, |this, cx| match chosen {
                Ok(Ok(Some(path))) => this.write_file(path, cx),
                Ok(Err(error)) => {
                    notices::error("The file dialog can't be shown", error.to_string(), cx);
                }
                _ => {}
            });
        })
        .detach();
    }

    pub fn write_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.settle(cx);
        let model = self.model().clone();
        cx.spawn(async move |this, cx| {
            let written = cx.background_spawn(async move { files::write(&path, &model.to_text()) });
            let written = written.await;
            let _ = this.update(cx, |this, cx| match written {
                Ok(link) => {
                    this.file = Some(link);
                    this.touched(cx);
                }
                Err(error) => notices::error("The model wasn't saved", error, cx),
            });
        })
        .detach();
    }
}
