//! What a page shows while there is nothing on it: an otter, a sentence, and
//! what to do next.

use gpui_kit::{component::v_flex, prelude::*, *};

use super::{ActiveLook as _, Letters as _, size};
use crate::registry::Setting;

/// Whether there are otters at all. Without them, the words stay.
pub static SHOW_OTTERS: Setting<bool> = Setting::new("appearance.otters", true);

/// What the otter does says what is going on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    /// Floats with a pebble: nothing here yet, and here is the first step.
    Float,
    /// Looks out of the water: a result is still to come.
    Peek,
    /// Dives, only its tail is left: nothing was found.
    Dive,
    /// Two hold paws: a connection is being made.
    Pair,
    /// Sleeps: all is quiet.
    Sleep,
}

impl Scene {
    #[cfg(test)]
    const ALL: [Self; 5] = [Self::Float, Self::Peek, Self::Dive, Self::Pair, Self::Sleep];

    pub fn path(self) -> &'static str {
        match self {
            Self::Float => "otters/float.svg",
            Self::Peek => "otters/peek.svg",
            Self::Dive => "otters/dive.svg",
            Self::Pair => "otters/pair.svg",
            Self::Sleep => "otters/sleep.svg",
        }
    }
}

/// The otter on its own, this many pixels wide. Nothing if the user wants none.
pub fn otter(scene: Scene, width: f32, cx: &App) -> Option<Img> {
    let picture = || {
        img(scene.path())
            .flex_shrink_0()
            .w(size(width))
            .h(size(width * 150. / 320.))
    };
    SHOW_OTTERS.get(cx).then(picture)
}

/// Fills the page while it is empty.
///
/// ```ignore
/// ui::empty(Scene::Dive, "Nothing found", "No table has this name.")
///     .child(ui::plain_button("all", "Show all"))
/// ```
#[derive(IntoElement)]
pub struct Empty {
    scene: Scene,
    title: SharedString,
    text: SharedString,
    actions: Vec<AnyElement>,
    is_large: bool,
    below: Option<AnyElement>,
}

pub fn empty(scene: Scene, title: impl Into<SharedString>, text: impl Into<SharedString>) -> Empty {
    Empty {
        scene,
        title: title.into(),
        text: text.into(),
        actions: Vec::new(),
        is_large: false,
        below: None,
    }
}

/// The first thing a new user sees.
pub fn welcome() -> Empty {
    Empty {
        is_large: true,
        ..empty(
            Scene::Float,
            "Welcome to Otterbase",
            "Add a database to get started, or open an SQLite file.",
        )
    }
}

impl Empty {
    /// Something that isn't a button, below those.
    pub fn below(mut self, below: impl IntoElement) -> Self {
        self.below = Some(below.into_any_element());
        self
    }
}

/// Its children are the buttons.
impl ParentElement for Empty {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.actions.extend(elements);
    }
}

impl RenderOnce for Empty {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (width, title) = match self.is_large {
            true => (420., 28.),
            false => (320., 18.),
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(size(10.))
            .p(size(24.))
            .overflow_hidden()
            .text_center()
            .children(otter(self.scene, width, cx))
            .child(
                div()
                    .mt(size(8.))
                    .title_font()
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(size(title))
                    .child(self.title),
            )
            .when(!self.text.is_empty(), |this| {
                this.child(
                    div()
                        .max_w(size(420.))
                        .text_size(size(14.))
                        .text_color(cx.look().quiet)
                        .child(self.text),
                )
            })
            .when(!self.actions.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .mt(size(8.))
                        .gap(size(8.))
                        .children(self.actions),
                )
            })
            .children(self.below)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AssetSource as _;

    use super::Scene;
    use crate::ui::Assets;

    #[test]
    fn every_scene_has_a_picture() {
        for scene in Scene::ALL {
            let picture = Assets.load(scene.path()).unwrap();
            assert!(picture.is_some(), "{scene:?}");
        }
    }
}
