//! What ran and what runs, with the output of the programs.

use gpui_kit::{
    assets::IconName,
    base::dock::DockPlacement,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, button::ButtonVariants as _,
        h_flex, list::ListItem, scroll::ScrollableElement as _, spinner::Spinner, v_flex,
    },
    prelude::*,
    *,
};

use super::run::{Entry, EntryState, Log, log};
use crate::{registry::Tool, state::State, ui};

pub struct Transfers {
    log: Entity<Log>,
    /// The newest if nothing was chosen.
    selected: Option<u64>,
    output: UniformListScrollHandle,
    /// Lines that were there when it last scrolled to the end.
    seen: (u64, usize),
    focus: FocusHandle,
}

impl Tool for Transfers {
    const ID: &'static str = "transfers";
    const TITLE: &'static str = "Transfers";
    const PLACEMENT: DockPlacement = DockPlacement::Bottom;
    const OFFERED: bool = true;
    const SIZE: Pixels = px(240.);

    fn is_busy(cx: &App) -> bool {
        super::run::is_running(cx)
    }

    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let log = log(cx);
        cx.observe(&log, |this, log, cx| {
            // A new one is what the user wants to see.
            if log.read(cx).entries.last().is_some_and(Entry::is_running)
                && this.current(cx).is_none_or(|entry| !entry.is_running())
            {
                this.selected = None;
            }
            cx.notify();
        })
        .detach();
        Self {
            log,
            selected: None,
            output: UniformListScrollHandle::new(),
            seen: (0, 0),
            focus: cx.focus_handle(),
        }
    }
}

impl Transfers {
    fn current<'a>(&self, cx: &'a App) -> Option<&'a Entry> {
        let entries = &self.log.read(cx).entries;
        let chosen = entries.iter().find(|entry| Some(entry.id) == self.selected);
        chosen.or(entries.last())
    }

    fn entry(&self, entry: &Entry, cx: &Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let id = entry.id;
        let (mark, detail) = match &entry.state {
            EntryState::Running(detail) => (Spinner::new().xsmall().into_any_element(), detail),
            EntryState::Done(detail) => (icon(IconName::CircleCheck, theme.success), detail),
            EntryState::Partial(detail) => (icon(IconName::TriangleAlert, theme.warning), detail),
            EntryState::Failed(detail) => (icon(IconName::CircleX, theme.danger), detail),
            EntryState::Cancelled => (
                icon(IconName::CircleStop, theme.muted_foreground),
                &"Stopped".into(),
            ),
        };
        let detail = detail.lines().next().unwrap_or_default().to_owned();
        let text = v_flex()
            .flex_1()
            .min_w_0()
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(entry.title.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(ui::clock(entry.started)),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(match entry.connection.is_empty() {
                        true => detail,
                        false => format!("{} · {detail}", entry.connection),
                    }),
            );
        let is_current = self.current(cx).is_some_and(|current| current.id == id);
        ListItem::new(("transfer", id))
            .selected(is_current)
            .px_2()
            .py_1()
            .child(h_flex().w_full().gap_2().child(mark).child(text))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(id);
                cx.notify();
            }))
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.current(cx);
        let running = current.filter(|entry| entry.is_running());
        let job = running.and_then(|entry| entry.job);
        let again = current.and_then(Entry::again);
        let has_output = current.is_some_and(|entry| !text_of(entry).is_empty());
        let can_clear = self.log.read(cx).entries.iter().any(|e| !e.is_running());
        h_flex()
            .flex_shrink_0()
            .p_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                ui::button("stop")
                    .icon(IconName::CircleStop)
                    .label("Stop")
                    .small()
                    .ghost()
                    .disabled(job.is_none())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let jobs = State::global(cx).jobs.clone();
                        if let Some(job) = job {
                            jobs.update(cx, |jobs, cx| jobs.cancel(job, cx));
                        }
                    })),
            )
            .when_some(again, |bar, again| {
                bar.child(
                    ui::button("again")
                        .icon(IconName::RotateCcw)
                        .label("Try again…")
                        .small()
                        .ghost()
                        .on_click(move |_, window, cx| again(window, cx)),
                )
            })
            .child(div().flex_1())
            .child(
                ui::button("copy")
                    .icon(IconName::Copy)
                    .small()
                    .ghost()
                    .disabled(!has_output)
                    .tooltip("Copy the output")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(text) = this.current(cx).map(text_of) {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    })),
            )
            .child(
                ui::button("clear")
                    .icon(IconName::Trash)
                    .small()
                    .ghost()
                    .disabled(!can_clear)
                    .tooltip("Remove what is over from the list")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.log.update(cx, |log, cx| log.clear(cx));
                    })),
            )
    }
}

fn icon(name: IconName, color: Hsla) -> AnyElement {
    Icon::new(name).small().text_color(color).into_any_element()
}

/// The error, if there is one, and everything that was said before.
fn text_of(entry: &Entry) -> String {
    let mut lines: Vec<&str> = entry.lines.iter().map(|line| line.as_ref()).collect();
    if let EntryState::Failed(error) = &entry.state {
        lines.extend(error.lines());
    }
    lines.join("\n")
}

impl Focusable for Transfers {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Transfers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, mono) = (
            theme.muted_foreground,
            theme.border,
            theme.mono_font_family.clone(),
        );
        let entries = &self.log.read(cx).entries;
        if entries.is_empty() {
            return div()
                .size_full()
                .p_4()
                .track_focus(&self.focus)
                .text_sm()
                .text_center()
                .text_color(muted)
                .child("Exports, imports, backups, and the like appear here.")
                .into_any_element();
        }
        let list: Vec<_> = entries.iter().rev().map(|e| self.entry(e, cx)).collect();
        let (id, output) = self
            .current(cx)
            .map(|entry| (entry.id, text_of(entry)))
            .unwrap_or_default();
        let lines: Vec<SharedString> = output.lines().map(|l| l.to_owned().into()).collect();
        // The end is what matters, until the user scrolls elsewhere.
        if self.seen != (id, lines.len()) {
            self.seen = (id, lines.len());
            if !lines.is_empty() {
                let last = lines.len() - 1;
                self.output.scroll_to_item(last, ScrollStrategy::Bottom);
            }
        }
        let output = match lines.is_empty() {
            true => div()
                .p_3()
                .text_sm()
                .text_color(muted)
                .child("Nothing to report.")
                .into_any_element(),
            false => uniform_list("output", lines.len(), move |range, _, _| {
                let line = |ix: usize| {
                    div()
                        .px_3()
                        .whitespace_nowrap()
                        .font_family(mono.clone())
                        .text_xs()
                        .line_height(px(18.))
                        .child(lines[ix].clone())
                };
                range.map(line).collect::<Vec<_>>()
            })
            .track_scroll(&self.output)
            .size_full()
            .into_any_element(),
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(self.header(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(
                        div()
                            .id("transfer-list")
                            .w(px(360.))
                            .flex_shrink_0()
                            .overflow_y_scroll()
                            .border_r_1()
                            .border_color(border)
                            .children(list),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .py_1()
                            .child(output)
                            .vertical_scrollbar(&self.output),
                    ),
            )
            .into_any_element()
    }
}
