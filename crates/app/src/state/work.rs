//! Whether anything is running right now, such as a statement. The water at
//! the bottom of the window moves as long as something is.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{App, Global};

#[derive(Default)]
struct Running(Rc<Cell<usize>>);

impl Global for Running {}

/// Something is running for as long as this is kept.
#[must_use]
pub struct Work(Rc<Cell<usize>>);

impl Drop for Work {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// Call this when something starts that the user waits for.
pub fn start(cx: &mut App) -> Work {
    // Tells those who watch, see `observe`.
    let count = cx.default_global::<Running>().0.clone();
    count.set(count.get() + 1);
    Work(count)
}

pub fn is_running(cx: &App) -> bool {
    let running = cx.try_global::<Running>();
    running.is_some_and(|running| running.0.get() > 0)
}

/// Calls this whenever something starts. Nobody is told about the end, as
/// what is kept is dropped anywhere: look at [`is_running`] now and then.
pub fn observe<T: 'static>(
    cx: &mut gpui_kit::Context<T>,
    changed: impl FnMut(&mut T, &mut gpui_kit::Context<T>) + 'static,
) {
    cx.default_global::<Running>();
    cx.observe_global::<Running>(changed).detach();
}
