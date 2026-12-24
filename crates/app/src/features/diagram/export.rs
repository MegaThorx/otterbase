//! Writes a diagram to a file.

use std::{path::PathBuf, sync::Arc};

use gpui_kit::{App, AppContext as _, SharedString};
use otterbase_core::diagram::{Colors, Drawing, png, svg};

use crate::state::{jobs, notices};

/// Pixels of a picture for each one of the drawing, which is sharp enough to
/// be printed.
const SCALE: f32 = 2.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Svg,
    Png,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Png => "png",
        }
    }
}

/// Asks where to, and writes the whole diagram.
pub fn save_file(
    drawing: Arc<Drawing>,
    title: SharedString,
    colors: Colors,
    format: Format,
    cx: &mut App,
) {
    let folder = std::env::home_dir().unwrap_or_default();
    let name = title
        .trim_start_matches("Diagram: ")
        .replace(['/', '\\', ':'], "_");
    let name = format!("{name}.{}", format.extension());
    let chosen = cx.prompt_for_new_path(&folder, Some(&name));
    cx.spawn(async move |cx| {
        let path = match chosen.await {
            Ok(Ok(Some(path))) => path,
            Ok(Err(error)) => {
                return cx.update(|cx| {
                    let title = "The file dialog can't be shown";
                    notices::error(title, error.to_string(), cx);
                });
            }
            _ => return,
        };
        cx.update(|cx| write(drawing, title, colors, format, path, cx));
    })
    .detach();
}

pub fn write(
    drawing: Arc<Drawing>,
    title: SharedString,
    colors: Colors,
    format: Format,
    path: PathBuf,
    cx: &mut App,
) {
    jobs::start("Save the diagram", cx, async move |_, cx| {
        let place = path.clone();
        let made = cx.background_spawn(async move {
            let text = svg(&drawing, &title, &colors);
            let (bytes, scale) = match format {
                Format::Svg => (text.into_bytes(), SCALE),
                Format::Png => {
                    let picture = png(&text, SCALE)?;
                    (picture.bytes, picture.scale)
                }
            };
            std::fs::write(place, bytes).map_err(|error| error.to_string())?;
            Ok::<f32, String>(scale)
        });
        let scale = made.await?;
        cx.update(|cx| {
            let place = path.display().to_string();
            let text = match scale < SCALE {
                // Somebody who zooms in would wonder.
                true => format!("{place}\nIt is less sharp, as it would get too large. An SVG file is always sharp."),
                false => place,
            };
            notices::info("Diagram saved", text, cx);
        });
        Ok::<(), String>(())
    });
}
