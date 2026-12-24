//! The water at the bottom of the window. It says where the user works, how
//! that goes, and moves while something runs.

use std::time::Duration;

use gpui_kit::{component::h_flex, prelude::*, *};

use crate::{
    registry::{Registry, Setting, Side},
    state::{State, work},
    ui::{ActiveLook as _, size},
};

pub static MOVES: Setting<bool> = Setting::new("appearance.waterline", true);

const HEIGHT: f32 = 38.;
/// From one crest to the next.
const PERIOD: f32 = 120.;
/// How high the waves are when all is calm, and while something runs.
const CALM: f32 = 3.;
const ROUGH: f32 = 4.5;
const TICK: Duration = Duration::from_millis(33);
/// How far the waves get in each tick.
const STEP: f32 = 1.1;

/// Only the waves. They are a view of their own so that nothing else is drawn
/// again when they move.
pub struct Water {
    offset: f32,
    height: f32,
    colors: (Hsla, Hsla),
    /// There while they move, and only then.
    moving: Option<Task<()>>,
}

impl Water {
    pub fn new(cx: &mut Context<Self>) -> Self {
        work::observe(cx, Self::go);
        Self {
            offset: 0.,
            height: CALM,
            colors: cx.look().water,
            moving: None,
        }
    }

    #[cfg(test)]
    pub fn is_moving(&self) -> bool {
        self.moving.is_some()
    }

    fn may_move(cx: &App) -> bool {
        work::is_running(cx) && MOVES.get(cx) && !cx.reduce_motion()
    }

    fn go(&mut self, cx: &mut Context<Self>) {
        if self.moving.is_some() || !Self::may_move(cx) {
            return;
        }
        self.moving = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update(cx, Self::tick);
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        }));
    }

    /// One step. Returns whether there are more.
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let is_rough = Self::may_move(cx);
        let (aim, step) = match is_rough {
            true => (ROUGH, 0.1),
            false => (CALM, -0.1),
        };
        self.offset = (self.offset + STEP) % (PERIOD * 100.);
        self.height = match is_rough {
            true => (self.height + step).min(aim),
            false => (self.height + step).max(aim),
        };
        cx.notify();
        let goes_on = is_rough || self.height > CALM;
        if !goes_on {
            self.moving = None;
        }
        goes_on
    }

    fn set_colors(&mut self, colors: (Hsla, Hsla), cx: &mut Context<Self>) {
        if self.colors != colors {
            self.colors = colors;
            cx.notify();
        }
    }
}

impl Render for Water {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (offset, height, (back, front)) = (self.offset, self.height, self.colors);
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let scale = size(1.).to_pixels(window.rem_size()).as_f32();
                // The one in front goes the other way, and faster.
                let one = (offset * 0.7, height, height + 1.);
                let two = (PERIOD / 2.6 - offset, height, height + 7.);
                for ((offset, height, top), color) in [(one, back), (two, front)] {
                    if let Some(path) = wave(bounds, offset, height, top, scale) {
                        window.paint_path(path, color);
                    }
                }
            },
        )
        .size_full()
    }
}

fn wave(bounds: Bounds<Pixels>, offset: f32, height: f32, top: f32, scale: f32) -> Option<Path> {
    let at = |x: f32, y: f32| bounds.origin + point(px(x * scale), px(y * scale));
    let (width, bottom) = (
        bounds.size.width.as_f32() / scale,
        bounds.size.height.as_f32() / scale,
    );
    let half = PERIOD / 2.;
    let mut x = offset.rem_euclid(PERIOD) - PERIOD;
    let mut path = PathBuilder::fill();
    path.move_to(at(x, top));
    let mut up = -1.;
    while x < width {
        let bend = top + up * height * 2.;
        path.curve_to(at(x + half, top), at(x + half / 2., bend));
        x += half;
        up = -up;
    }
    path.line_to(at(x, bottom));
    path.line_to(at(offset.rem_euclid(PERIOD) - PERIOD, bottom));
    path.close();
    path.build().ok()
}

/// The water with everything that features say about the state of things.
pub fn waterline(water: &Entity<Water>, window: &mut Window, cx: &mut App) -> impl IntoElement {
    let connections = State::global(cx).connections.read(cx);
    let profile = connections.active().and_then(|id| connections.profile(id));
    let environment = profile.map(|profile| profile.environment);
    let look = *cx.look();
    let colors = look.water_of(environment.unwrap_or_default());
    if water.read(cx).colors != colors {
        water.update(cx, |water, cx| water.set_colors(colors, cx));
    }
    let items = Registry::global(cx).status.clone();
    let mut sides = [Vec::new(), Vec::new()];
    for item in items {
        if let Some(element) = (item.render)(window, cx) {
            let side = usize::from(item.side == Side::Right);
            sides[side].push(div().id(item.id).min_w_0().child(element));
        }
    }
    let [left, right] = sides.map(|items| h_flex().min_w_0().gap(size(14.)).children(items));
    let waves = AnyView::from(water.clone());
    let style = StyleRefinement::default().absolute().size_full();
    div()
        .id("waterline")
        .relative()
        .flex_shrink_0()
        .w_full()
        .h(size(HEIGHT))
        .overflow_hidden()
        .child(gpui_kit::base::cached_unless_a11y(waves, style, window))
        .child(
            h_flex()
                .absolute()
                .left(size(16.))
                .right(size(16.))
                .bottom(size(3.))
                .h(size(20.))
                .gap(size(14.))
                .justify_between()
                .text_size(size(12.5))
                .text_color(look.text)
                .child(left)
                .child(right.flex_shrink_0()),
        )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{AppContext as _, TestAppContext};
    use otterbase_store::Store;

    use super::{MOVES, Water};
    use crate::{state::work, tests::TestApp};

    #[gpui_kit::test]
    fn the_water_is_still_unless_something_runs(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let water = app.update(|_, cx| cx.new(Water::new));
        let state = |app: &mut TestApp| {
            app.update(|_, cx| (water.read(cx).is_moving(), water.read(cx).offset))
        };
        app.pass(Duration::from_secs(1));
        assert_eq!(state(&mut app), (false, 0.));

        let one = app.update(|_, cx| work::start(cx));
        let two = app.update(|_, cx| work::start(cx));
        app.pass(Duration::from_secs(1));
        drop(one);
        app.pass(Duration::from_secs(1));
        assert!(state(&mut app).0);
        // It comes to rest, and then nothing is drawn any more.
        drop(two);
        for _ in 0..40 {
            app.pass(Duration::from_millis(50));
        }
        let (is_moving, offset) = state(&mut app);
        assert!(!is_moving && offset > 0.);
        app.pass(Duration::from_secs(5));
        assert_eq!(state(&mut app), (false, offset));

        app.update(|_, cx| MOVES.set(false, cx));
        let _work = app.update(|_, cx| work::start(cx));
        app.pass(Duration::from_secs(1));
        assert_eq!(state(&mut app), (false, offset));
    }
}
