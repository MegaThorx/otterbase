//! The rows and messages of the call.

use std::time::SystemTime;

use gpui_kit::{component::h_flex, prelude::*, *};
use otterbase_core::QueryEvent;

use crate::ui::{self, ActiveLook as _, Letters as _, Results, size};

/// Older ones are dropped. A loop can raise any number of them.
const MAX_MESSAGES: usize = 5_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Notice,
    Warning,
    Error,
}

struct Message {
    time: SystemTime,
    kind: Kind,
    text: SharedString,
}

pub struct Output {
    messages: Vec<Message>,
    results: Option<Entity<Results>>,
    /// Whether the result has something to show.
    has_rows: bool,
    shows_rows: bool,
    list: ListState,
}

impl Output {
    pub fn new() -> Self {
        Self {
            messages: Vec::new(),
            results: None,
            has_rows: false,
            shows_rows: false,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        *self = Self::new();
        cx.notify();
    }

    pub fn say(&mut self, kind: Kind, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        if self.messages.len() >= MAX_MESSAGES {
            let half = MAX_MESSAGES / 2;
            self.messages.drain(..half);
            self.list.splice(0..half, 0);
        }
        self.messages.push(Message {
            time: SystemTime::now(),
            kind,
            text: text.into(),
        });
        let end = self.messages.len() - 1;
        self.list.splice(end..end, 1);
        self.list.scroll_to_reveal_item(end);
        cx.notify();
    }

    #[cfg(test)]
    pub fn texts(&self) -> Vec<String> {
        self.messages.iter().map(|m| m.text.to_string()).collect()
    }

    #[cfg(test)]
    pub fn shows_rows(&self) -> bool {
        self.shows_rows
    }

    #[cfg(test)]
    pub fn rows(&self, cx: &App) -> usize {
        let results = self.results.as_ref();
        results.map_or(0, |results| {
            results.read(cx).table.read(cx).delegate().rows()
        })
    }

    pub fn apply(&mut self, event: QueryEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            QueryEvent::Notice(notice) => {
                let kind = match notice.severity.as_str() {
                    "WARNING" => Kind::Warning,
                    _ => Kind::Notice,
                };
                self.say(kind, format!("{}: {}", notice.severity, notice.message), cx);
            }
            // Said with the place where it happened when the call is over.
            QueryEvent::Failed(_) => self.shows_rows = false,
            QueryEvent::Columns(_) => {
                let results = cx.new(|cx| Results::new("", window, cx));
                results.update(cx, |results, cx| {
                    results.apply(event, cx);
                    let why = "These are the rows of a call.".into();
                    results
                        .grid
                        .update(cx, |grid, cx| grid.set_source(Err(why), None, cx));
                });
                self.results = Some(results);
            }
            event => {
                // The columns are known long before a row is, and until then
                // the messages matter more.
                let has_come = matches!(event, QueryEvent::Rows(_) | QueryEvent::Finished { .. });
                if has_come && self.results.is_some() && !self.has_rows {
                    self.has_rows = true;
                    self.shows_rows = true;
                    cx.notify();
                }
                if let Some(results) = &self.results {
                    results.update(cx, |results, cx| results.apply(event, cx));
                }
            }
        }
    }

    fn message(&self, ix: usize, cx: &App) -> AnyElement {
        let Some(message) = self.messages.get(ix) else {
            return div().into_any_element();
        };
        let look = *cx.look();
        let color = match message.kind {
            Kind::Plain => look.text,
            Kind::Notice => look.quiet,
            Kind::Warning => look.warning,
            Kind::Error => look.danger,
        };
        h_flex()
            .w_full()
            .items_start()
            .gap(size(12.))
            .px(size(12.))
            .py(size(4.))
            .body()
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(look.quiet)
                    .child(ui::clock(message.time)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(color)
                    .child(message.text.clone()),
            )
            .into_any_element()
    }
}

impl Render for Output {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *cx.look();
        let messages = match self.messages.len() {
            0 => "Messages".to_owned(),
            count => format!("Messages ({})", ui::grouped(count)),
        };
        let body = match &self.results {
            Some(results) if self.shows_rows => results.clone().into_any_element(),
            _ if self.messages.is_empty() => div()
                .px(size(16.))
                .py(size(4.))
                .body()
                .text_color(look.quiet)
                .child("What the routine reports and returns is shown here.")
                .into_any_element(),
            _ => {
                let this = cx.entity();
                list(self.list.clone(), move |ix, _, cx| {
                    this.read(cx).message(ix, cx)
                })
                .size_full()
                .into_any_element()
            }
        };
        let mut titles = vec![SharedString::from(messages)];
        titles.extend(self.has_rows.then(|| "Result".into()));
        let this = cx.weak_entity();
        ui::card(cx)
            .m(size(12.))
            .mt(size(4.))
            .p_0()
            .gap_0()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(h_flex().flex_shrink_0().p(size(8.)).child(ui::segments(
                "output",
                titles,
                usize::from(self.shows_rows && self.has_rows),
                move |ix, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.shows_rows = ix == 1;
                        cx.notify();
                    });
                },
            )))
            .child(div().flex_1().min_h_0().child(body))
    }
}
