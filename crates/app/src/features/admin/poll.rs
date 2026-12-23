use std::time::{Duration, Instant};

use gpui_kit::{prelude::*, *};
use otterbase_core::QueryError;

use super::server::{Link, Server};

/// Reads something from the server, and again after a while, for as long as
/// somebody looks at it. A view calls [`Poll::look`] each time it is drawn.
/// If it wasn't drawn since the last answer, it isn't visible, and the reading
/// stops until it is.
#[derive(Default)]
pub struct Poll {
    pub error: Option<SharedString>,
    read_at: Option<Instant>,
    is_seen: bool,
    /// The session it reads with.
    link: u64,
    every: Option<Duration>,
    work: Option<Task<()>>,
}

impl Poll {
    /// Whether there was an answer.
    pub fn has_read(&self) -> bool {
        self.read_at.is_some()
    }

    /// Reads as soon as somebody looks.
    pub fn restart(&mut self) {
        self.work = None;
        self.read_at = None;
    }

    /// `every` is `None` to read only once. `field` finds this again in the
    /// view.
    pub fn look<V: 'static, T: 'static>(
        &mut self,
        server: &Entity<Server>,
        every: Option<Duration>,
        field: fn(&mut V) -> &mut Self,
        read: impl AsyncFn(&Link) -> Result<T, QueryError> + 'static,
        got: impl Fn(&mut V, T, &mut Context<V>) + 'static,
        cx: &mut Context<V>,
    ) {
        self.is_seen = true;
        let Some(link) = server.read(cx).link().cloned() else {
            self.work = None;
            return;
        };
        if self.link != link.number || self.every != every {
            self.work = None;
            if self.link != link.number {
                self.read_at = None;
            }
            (self.link, self.every) = (link.number, every);
        }
        if self.work.is_some() {
            return;
        }
        let wait = match (self.read_at, every) {
            (None, _) => Duration::ZERO,
            (Some(at), Some(every)) => every.saturating_sub(at.elapsed()),
            (Some(_), None) => return,
        };
        let server = server.downgrade();
        self.work = Some(cx.spawn(async move |view, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            loop {
                let answer = read(&link).await;
                let updated = view.update(cx, |view, cx| {
                    let poll = field(view);
                    poll.read_at = Some(Instant::now());
                    poll.is_seen = false;
                    match answer {
                        Ok(answer) => {
                            poll.error = None;
                            got(view, answer, cx);
                        }
                        Err(error) => poll.error = Some(error.message.into()),
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
                if link.session.is_closed() {
                    let _ = server.update(cx, |server, cx| server.lost(link.number, cx));
                    return;
                }
                let Some(every) = every else {
                    return;
                };
                cx.background_executor().timer(every).await;
                let goes_on = view.update(cx, |view, _| {
                    let poll = field(view);
                    if !poll.is_seen {
                        poll.work = None;
                    }
                    poll.is_seen
                });
                if !goes_on.unwrap_or_default() {
                    return;
                }
            }
        }));
    }
}
