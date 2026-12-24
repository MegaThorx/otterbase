use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString, assets::AllAssets};

/// The icons of the toolkit, and our own pictures.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        macro_rules! ours {
            ($($name:literal)*) => {
                match path {
                    $(concat!("otters/", $name, ".svg") => Some(
                        include_bytes!(concat!("../../../../assets/otters/", $name, ".svg"))
                            .as_slice(),
                    ),)*
                    _ => None,
                }
            };
        }
        if let Some(corner) = corner(path) {
            return Ok(Some(Cow::Borrowed(corner.as_bytes())));
        }
        match ours!("head" "float" "peek" "dive" "pair" "sleep") {
            Some(picture) => Ok(Some(Cow::Borrowed(picture))),
            None => AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        AllAssets.list(path)
    }
}

/// What is outside of a round corner, see `ui::round_corners`.
fn corner(path: &str) -> Option<&'static str> {
    macro_rules! shape {
        ($path:literal) => {
            concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d=""#,
                $path,
                r#""/></svg>"#
            )
        };
    }
    match path {
        "corners/top-left.svg" => Some(shape!("M0 0H16A16 16 0 0 0 0 16Z")),
        "corners/top-right.svg" => Some(shape!("M16 0V16A16 16 0 0 0 0 0Z")),
        "corners/bottom-right.svg" => Some(shape!("M16 16H0A16 16 0 0 0 16 0Z")),
        "corners/bottom-left.svg" => Some(shape!("M0 16V0A16 16 0 0 0 16 16Z")),
        _ => None,
    }
}
