//! The tab with all jobs, and how each of them went.

use std::time::Duration;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogAction, DialogClose, DialogFooter},
        h_flex,
        menu::{PopupMenu, PopupMenuItem},
        table::TableEvent,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_store::{RunState, Schedule, ScheduleRun};
use uuid::Uuid;

use super::{
    editor,
    scheduler::{Scheduler, scheduler},
};
use crate::{
    registry::{Document, DocumentEvent, Saved},
    state::State,
    ui::{self, Record, RecordColumn, RecordTable, RecordTableExt as _, record_table, record_view},
};

/// How often a page that is on show looks for news.
const LOOK: Duration = Duration::from_secs(1);

struct JobRow {
    job: Schedule,
    last: Option<ScheduleRun>,
    next: SharedString,
}

fn state_name(state: RunState) -> &'static str {
    match state {
        RunState::Running => "Running",
        RunState::Done => "Done",
        RunState::Partial => "Done in part",
        RunState::Failed => "Failed",
        RunState::Skipped => "Left out",
    }
}

fn state_color(state: RunState, cx: &App) -> Hsla {
    let theme = cx.theme();
    match state {
        RunState::Running => theme.info,
        RunState::Done => theme.success,
        RunState::Partial => theme.warning,
        RunState::Failed => theme.danger,
        RunState::Skipped => theme.muted_foreground,
    }
}

fn state_view(state: RunState, cx: &App) -> AnyElement {
    let icon = match state {
        RunState::Running => IconName::LoaderCircle,
        RunState::Done => IconName::CircleCheck,
        RunState::Partial => IconName::TriangleAlert,
        RunState::Failed => IconName::CircleX,
        RunState::Skipped => IconName::SkipForward,
    };
    h_flex()
        .gap_1p5()
        .text_color(state_color(state, cx))
        .child(Icon::new(icon).xsmall())
        .child(state_name(state))
        .into_any_element()
}

fn took(run: &ScheduleRun) -> String {
    let end = run.ended.unwrap_or_else(std::time::SystemTime::now);
    ui::duration(end.duration_since(run.started).unwrap_or_default())
}

impl Record for JobRow {
    fn key(&self) -> u64 {
        ui::record_key(self.job.id)
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("Name", 220., |row: &Self| row.job.plan.name.clone()),
            RecordColumn::new("Runs", 220., |row: &Self| row.job.plan.when.describe()),
            RecordColumn::new("Next", 130., |row: &Self| row.next.to_string()),
            RecordColumn::new("Last", 130., |row: &Self| {
                let last = row.last.as_ref();
                last.map_or("Not yet".into(), |run| ui::moment(run.started))
            }),
            RecordColumn::new("Result", 130., |row: &Self| {
                let last = row.last.as_ref();
                last.map_or("", |run| state_name(run.state)).into()
            })
            .draw(|row, cx| match &row.last {
                Some(run) => state_view(run.state, cx),
                None => div().into_any_element(),
            }),
            RecordColumn::new("Took", 100., |row: &Self| {
                row.last.as_ref().map_or(String::new(), took)
            }),
            RecordColumn::new("What happened", 420., |row: &Self| {
                let last = row.last.as_ref();
                last.map_or(String::new(), |run| run.summary.clone())
            }),
        ]
    }
}

struct RunRow(ScheduleRun);

impl Record for RunRow {
    fn key(&self) -> u64 {
        ui::record_key(self.0.id)
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("Started", 130., |row: &Self| ui::moment(row.0.started)),
            RecordColumn::new("Result", 120., |row: &Self| state_name(row.0.state).into())
                .draw(|row, cx| state_view(row.0.state, cx)),
            RecordColumn::new("Took", 90., |row: &Self| took(&row.0)),
            RecordColumn::new("Started by", 90., |row: &Self| {
                match row.0.by_hand {
                    true => "You",
                    false => "Schedule",
                }
                .into()
            }),
            RecordColumn::new("What happened", 300., |row: &Self| row.0.summary.clone()),
        ]
    }
}

pub struct SchedulePage {
    scheduler: Entity<Scheduler>,
    table: RecordTable<JobRow>,
    /// Of the job that is selected.
    runs: RecordTable<RunRow>,
    selected: Option<Uuid>,
    reading: Task<()>,
    /// Goes on for as long as the page is drawn.
    looking: Option<Task<()>>,
    focus: FocusHandle,
}

impl EventEmitter<DocumentEvent> for SchedulePage {}

impl Document for SchedulePage {
    const KIND: &'static str = "schedule";

    fn open(_: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let scheduler = scheduler(cx);
        let table = record_table(job_menu, window, cx);
        cx.subscribe(&table, |this, table, event, cx| match event {
            TableEvent::SelectRow(_) | TableEvent::ClearSelection => {
                let selected = table.selected(cx).map(|row| row.job.id);
                if this.selected != selected {
                    this.selected = selected;
                    this.runs.set_rows(Vec::new(), cx);
                    this.runs.update(cx, |runs, cx| runs.clear_selection(cx));
                    this.read_runs(cx);
                }
                cx.notify();
            }
            _ => {}
        })
        .detach();
        cx.subscribe_in(&table, window, |_, table, event, window, cx| {
            if matches!(event, TableEvent::DoubleClickedRow(_)) {
                let job = table.selected(cx).map(|row| row.job.clone());
                if let Some(job) = job {
                    editor::show(job, window, cx);
                }
            }
        })
        .detach();
        let runs = record_table(|_: &RunRow, menu, _, _| menu, window, cx);
        runs.set_message("It hasn't run yet.", cx);
        cx.subscribe(&runs, |_, _, event, cx| {
            if matches!(event, TableEvent::SelectRow(_) | TableEvent::ClearSelection) {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&scheduler, |this, _, cx| this.show_jobs(cx))
            .detach();
        let mut this = Self {
            scheduler,
            table,
            runs,
            selected: None,
            reading: Task::ready(()),
            looking: None,
            focus: cx.focus_handle(),
        };
        this.show_jobs(cx);
        this
    }

    fn save(&self, _: &App) -> Saved {
        Saved::default()
    }

    fn title(&self, _: &App) -> SharedString {
        "Scheduled jobs".into()
    }

    fn icon(&self) -> IconName {
        IconName::CalendarClock
    }
}

fn job_menu(row: &JobRow, menu: PopupMenu, _: &mut Window, cx: &mut App) -> PopupMenu {
    let id = row.job.id;
    let is_running = scheduler(cx).read(cx).is_running(id);
    let has_failed = matches!(&row.last, Some(run) if run.state == RunState::Failed);
    let is_paused = row.job.is_paused;
    let (edited, deleted) = (row.job.clone(), row.job.clone());
    menu.item(
        PopupMenuItem::new(if has_failed { "Try again" } else { "Run now" })
            .disabled(is_running)
            .on_click(move |_, _, cx| run_now(id, cx)),
    )
    .item(
        PopupMenuItem::new("Edit…")
            .on_click(move |_, window, cx| editor::show(edited.clone(), window, cx)),
    )
    .item(
        PopupMenuItem::new(if is_paused { "Go on" } else { "Pause" })
            .on_click(move |_, _, cx| pause(id, !is_paused, cx)),
    )
    .separator()
    .item(
        PopupMenuItem::new("Delete…")
            .on_click(move |_, window, cx| delete(deleted.clone(), window, cx)),
    )
}

fn run_now(id: Uuid, cx: &mut App) {
    scheduler(cx).update(cx, |scheduler, cx| scheduler.run_now(id, cx));
}

fn pause(id: Uuid, is_paused: bool, cx: &mut App) {
    scheduler(cx).update(cx, |scheduler, cx| scheduler.pause(id, is_paused, cx));
}

fn delete(job: Schedule, window: &mut Window, cx: &mut App) {
    let title = format!("Delete “{}”?", job.plan.name);
    window.open_dialog(cx, move |dialog, _, _| {
        let id = job.id;
        dialog
            .title(title.clone())
            .w(px(440.))
            .child(
                "It doesn't run any more, and its history goes away. The files that it wrote stay.",
            )
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                    .child(
                        DialogAction::new()
                            .child(Button::new("delete-job").label("Delete").danger()),
                    ),
            )
            .on_ok(move |_, _, cx| {
                scheduler(cx).update(cx, |scheduler, cx| scheduler.delete(id, cx));
                true
            })
    });
    ui::hold_focus(window, cx);
}

impl SchedulePage {
    fn show_jobs(&mut self, cx: &mut Context<Self>) {
        let scheduler = self.scheduler.read(cx);
        let rows = scheduler.jobs.iter().map(|job| JobRow {
            last: scheduler.last.get(&job.id).cloned(),
            next: match (job.is_paused, scheduler.next(job)) {
                (true, _) => "Paused".into(),
                (false, Some(next)) => ui::moment(next).into(),
                (false, None) => "Only by hand".into(),
            },
            job: job.clone(),
        });
        let rows: Vec<_> = rows.collect();
        let first = rows.first().map(|row| row.job.id);
        self.table.set_rows(rows, cx);
        let is_there = self.scheduler.read(cx).jobs.iter();
        let is_there = is_there
            .map(|job| job.id)
            .any(|id| Some(id) == self.selected);
        if !is_there {
            self.selected = first;
            if first.is_some() {
                self.table
                    .update(cx, |table, cx| table.set_selected_row(0, cx));
            }
        }
        self.read_runs(cx);
        cx.notify();
    }

    fn read_runs(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            return self.runs.set_rows(Vec::new(), cx);
        };
        let runs = State::global(cx).store.schedules().runs(id);
        self.reading = cx.spawn(async move |this, cx| {
            let runs = runs.recv().await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.runs
                    .set_rows(runs.into_iter().map(RunRow).collect(), cx);
                cx.notify();
            });
        });
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        if self.looking.is_none() {
            self.looking = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LOOK).await;
                let _ = this.update(cx, |this, cx| {
                    this.looking = None;
                    this.scheduler.update(cx, Scheduler::refresh);
                    // If it is still on show, drawing it goes on with this.
                    cx.notify();
                });
            }));
        }
    }

    fn job<'a>(&self, cx: &'a App) -> Option<&'a Schedule> {
        let jobs = &self.scheduler.read(cx).jobs;
        jobs.iter().find(|job| Some(job.id) == self.selected)
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let job = self.job(cx).cloned();
        let scheduler = self.scheduler.read(cx);
        let is_running = job.as_ref().is_some_and(|job| scheduler.is_running(job.id));
        let is_paused = job.as_ref().is_some_and(|job| job.is_paused);
        let nothing = job.is_none();
        let id = job.as_ref().map(|job| job.id).unwrap_or_default();
        let (edited, deleted) = (job.clone(), job);
        let button = |id: &'static str, icon: IconName, label: &'static str| {
            Button::new(id).icon(icon).label(label).small().ghost()
        };
        h_flex()
            .flex_shrink_0()
            .px_2()
            .py_1p5()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                button("new", IconName::Plus, "New job")
                    .on_click(|_, window, cx| super::new_job(window, cx)),
            )
            .child(
                button("run", IconName::Play, "Run now")
                    .disabled(nothing || is_running)
                    .on_click(move |_, _, cx| run_now(id, cx)),
            )
            .child(
                button("edit", IconName::Pencil, "Edit…")
                    .disabled(nothing)
                    .on_click(move |_, window, cx| {
                        if let Some(job) = edited.clone() {
                            editor::show(job, window, cx);
                        }
                    }),
            )
            .child(match is_paused {
                true => button("pause", IconName::CirclePlay, "Go on")
                    .on_click(move |_, _, cx| pause(id, false, cx)),
                false => button("pause", IconName::Pause, "Pause")
                    .disabled(nothing)
                    .on_click(move |_, _, cx| pause(id, true, cx)),
            })
            .child(
                button("delete", IconName::Trash, "Delete…")
                    .disabled(nothing)
                    .on_click(move |_, window, cx| {
                        if let Some(job) = deleted.clone() {
                            delete(job, window, cx);
                        }
                    }),
            )
    }

    /// What the run that is selected said, or the last one.
    fn log(&self, cx: &App) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let runs = self.runs.read(cx).delegate();
        let run = self.runs.selected(cx).or_else(|| runs.row(0));
        let log = run.map_or(String::new(), |RunRow(run)| run.log.clone());
        let title = run.map_or("Log".into(), |RunRow(run)| {
            format!("Log of {}", ui::moment(run.started))
        });
        let lines = log.lines().map(|line| {
            let line = if line.is_empty() { " " } else { line };
            div().child(SharedString::from(line.to_owned()))
        });
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(28.))
                    .px_3()
                    .gap_2()
                    .justify_between()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(title)
                    .when(!log.is_empty(), |this| {
                        this.child(ui::copy_button("copy-log", log.clone()))
                    }),
            )
            .child(
                div()
                    .id("log")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .pb_2()
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .children(lines),
            )
    }

    fn placeholder(&self, cx: &App) -> impl IntoElement + use<> {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .text_center()
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .max_w(px(460.))
                    .child(
                        "Backups, exports, imports, and SQL can run by themselves, also while \
                     Otterbase is closed. Every dialog for them has a button “Schedule…”.",
                    ),
            )
            .child(
                Button::new("first")
                    .label("New job")
                    .primary()
                    .on_click(|_, window, cx| super::new_job(window, cx)),
            )
    }
}

impl Focusable for SchedulePage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SchedulePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.look(cx);
        let border = cx.theme().border;
        let scheduler = self.scheduler.read(cx);
        let (problem, hint) = (scheduler.problem.clone(), scheduler.hint.clone());
        let is_empty = scheduler.jobs.is_empty();
        let is_ready = scheduler.is_ready;
        let page = v_flex()
            .key_context("Schedule")
            .size_full()
            .track_focus(&self.focus);
        if is_empty {
            return page.when(is_ready, |page| page.child(self.placeholder(cx)));
        }
        let banner = match (problem, hint) {
            (Some(problem), _) => Some(ui::banner(problem, true, cx)),
            (None, Some(hint)) => Some(ui::banner(hint, false, cx)),
            (None, None) => None,
        };
        page.child(self.toolbar(cx))
            .children(banner)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(record_view(&self.table, "Scheduled jobs")),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .border_r_1()
                            .border_color(border)
                            .child(record_view(&self.runs, "Runs")),
                    )
                    .child(div().flex_1().min_w_0().h_full().child(self.log(cx))),
            )
    }
}
