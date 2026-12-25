//! What ran and what runs, with the output of the programs.

use gpui_kit::{
    assets::IconName,
    base::dock::DockPlacement,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, progress::Progress,
        scroll::ScrollableElement as _, spinner::Spinner, v_flex,
    },
    prelude::*,
    *,
};

use super::run::{Entry, EntryState, Log, log};
use crate::{
    registry::Tool,
    state::State,
    ui::{self, ActiveLook as _, Letters as _, Scene, size},
};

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
    const SIZE: Pixels = px(268.);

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
        let look = *cx.look();
        let id = entry.id;
        let (mark, detail) = match &entry.state {
            EntryState::Running(detail) => (Spinner::new().small().into_any_element(), detail),
            EntryState::Done(detail) => (icon(IconName::CircleCheck, look.success), detail),
            EntryState::Partial(detail) => (icon(IconName::TriangleAlert, look.warning), detail),
            EntryState::Failed(detail) => (icon(IconName::CircleX, look.danger), detail),
            EntryState::Cancelled => (icon(IconName::CircleStop, look.quiet), &"Stopped".into()),
        };
        let detail = detail.lines().next().unwrap_or_default().to_owned();
        let detail = match entry.connection.is_empty() {
            true => detail,
            false => format!("{} · {detail}", entry.connection),
        };
        let is_current = self.current(cx).is_some_and(|current| current.id == id);
        let quiet = if is_current { look.text } else { look.quiet };
        let text = v_flex()
            .flex_1()
            .min_w_0()
            .child(div().title_font().truncate().child(entry.title.clone()))
            .child(
                div()
                    .small_text()
                    .truncate()
                    .text_color(quiet)
                    .child(detail),
            );
        let running = entry.job.filter(|_| entry.is_running());
        let end = match running {
            Some(job) => self.running(job, cx).into_any_element(),
            None => div()
                .flex_shrink_0()
                .small_text()
                .text_color(quiet)
                .child(ui::clock(entry.started))
                .into_any_element(),
        };
        h_flex()
            .id(("transfer", id))
            .test_support()
            .role(Role::ListItem)
            .aria_label(entry.title.clone())
            .aria_selected(is_current)
            .w_full()
            .min_h(size(50.))
            .px(size(12.))
            .gap(size(12.))
            .rounded(size(12.))
            .body()
            .when(is_current, |this| this.bg(look.chosen))
            .when(!is_current, |this| {
                this.hover(move |this| this.bg(look.chosen.opacity(0.35)))
            })
            .child(div().w(size(18.)).flex_shrink_0().child(mark))
            .child(text)
            .child(end)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(id);
                cx.notify();
            }))
    }

    /// How far a job is, and a way to stop it.
    fn running(&self, job: u64, cx: &Context<Self>) -> impl IntoElement + use<> {
        let jobs = State::global(cx).jobs.clone();
        let mut running = jobs.read(cx).running().iter();
        let share = running
            .find(|known| known.id == job)
            .and_then(|known| known.progress);
        h_flex()
            .flex_shrink_0()
            .gap(size(4.))
            .children(share.map(|share| {
                Progress::new(("share", job))
                    .w(size(80.))
                    .h(size(8.))
                    .value(share.clamp(0., 1.) * 100.)
            }))
            .child(
                ui::ghost_button(("stop", job), "Stop").on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    jobs.update(cx, |jobs, cx| jobs.cancel(job, cx));
                }),
            )
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.current(cx);
        let again = current.and_then(Entry::again);
        let has_output = current.is_some_and(|entry| !text_of(entry).is_empty());
        let can_clear = self.log.read(cx).entries.iter().any(|e| !e.is_running());
        ui::bar()
            .min_h(size(46.))
            .child(div().part_title().px(size(4.)).child("Transfers"))
            .child(ui::gap())
            .when_some(again, |bar, again| {
                bar.child(
                    ui::ghost_button("again", "Try again…")
                        .icon(IconName::RotateCcw)
                        .on_click(move |_, window, cx| again(window, cx)),
                )
            })
            .child(
                ui::icon_button("copy", IconName::Copy, "Copy the log", cx)
                    .disabled(!has_output)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(text) = this.current(cx).map(text_of) {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    })),
            )
            .child(
                ui::icon_button("clear", IconName::Trash, "Remove those that are over", cx)
                    .disabled(!can_clear)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.log.update(cx, |log, cx| log.clear(cx));
                    })),
            )
    }
}

fn icon(name: IconName, color: Hsla) -> AnyElement {
    Icon::new(name)
        .size(size(18.))
        .text_color(color)
        .into_any_element()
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
        let look = *cx.look();
        let mono = cx.theme().mono_font_family.clone();
        let entries = &self.log.read(cx).entries;
        if entries.is_empty() {
            return div()
                .size_full()
                .track_focus(&self.focus)
                .child(ui::empty(
                    Scene::Sleep,
                    "Nothing has run yet",
                    "Exports, imports, backups, and the like appear here.",
                ))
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
                .px(size(14.))
                .body()
                .text_color(look.quiet)
                .child("Nothing to report.")
                .into_any_element(),
            false => uniform_list("output", lines.len(), move |range, _, _| {
                let line = |ix: usize| {
                    div()
                        .px(size(14.))
                        .whitespace_nowrap()
                        .font_family(mono.clone())
                        .small_text()
                        .line_height(size(19.))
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
                    .px(size(12.))
                    .pb(size(12.))
                    .gap(size(12.))
                    .child(
                        v_flex()
                            .id("transfer-list")
                            .role(Role::List)
                            .w(size(440.))
                            .flex_shrink_0()
                            .overflow_y_scroll()
                            .children(list),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .py(size(8.))
                            .rounded(size(12.))
                            .bg(look.field)
                            .child(output)
                            .vertical_scrollbar(&self.output),
                    ),
            )
            .into_any_element()
    }
}
