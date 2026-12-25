//! The tab with all jobs, and how each of them went.

use std::time::Duration;

use gpui_kit::{
    assets::IconName,
    base::actions::{SelectDown, SelectUp},
    component::{
        ActiveTheme as _, Disableable as _, Icon, h_flex, menu::ContextMenuExt as _,
        table::TableEvent, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::schedule::{MailWhen, Plan};
use otterbase_store::{RunState, Schedule, ScheduleRun};
use uuid::Uuid;

use super::{
    editor,
    scheduler::{Scheduler, scheduler},
};
use crate::{
    features::transfer::parts,
    registry::{Document, DocumentEvent, Saved},
    state::State,
    ui::{
        self, ActiveLook as _, Letters as _, Record, RecordColumn, RecordTable,
        RecordTableExt as _, Scene, menus::Entry, record_table, record_view, size,
    },
};

/// How often a page that is on show looks for news.
const LOOK: Duration = Duration::from_secs(1);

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
    let look = cx.look();
    match state {
        RunState::Running => look.info,
        RunState::Done => look.success,
        RunState::Partial => look.warning,
        RunState::Failed => look.danger,
        RunState::Skipped => look.quiet,
    }
}

fn state_icon(state: RunState) -> IconName {
    match state {
        RunState::Running => IconName::LoaderCircle,
        RunState::Done => IconName::CircleCheck,
        RunState::Partial => IconName::TriangleAlert,
        RunState::Failed => IconName::CircleX,
        RunState::Skipped => IconName::SkipForward,
    }
}

fn state_view(state: RunState, cx: &App) -> AnyElement {
    h_flex()
        .gap(size(6.))
        .child(
            Icon::new(state_icon(state))
                .size(size(15.))
                .text_color(state_color(state, cx)),
        )
        .child(state_name(state))
        .into_any_element()
}

fn took(run: &ScheduleRun) -> String {
    let end = run.ended.unwrap_or_else(std::time::SystemTime::now);
    ui::duration(end.duration_since(run.started).unwrap_or_default())
}

/// What a job does, a line for each step.
fn describe(plan: &Plan) -> Vec<String> {
    let steps = plan.steps.iter().map(|step| {
        let on = match step.connection_name.is_empty() {
            true => String::new(),
            false => format!(" on {}", step.connection_name),
        };
        let details = step.details().map(|details| format!(". {details}"));
        format!("{}{on}{}", step.title(), details.unwrap_or_default())
    });
    let mail = plan.mail.as_ref().map(|mail| {
        let when = match mail.when {
            MailWhen::Failure => "if it fails",
            MailWhen::Success => "if it works",
            MailWhen::Always => "each time",
        };
        format!("Sends a mail to {} {when}", mail.to.join(", "))
    });
    steps.chain(mail).collect()
}

struct RunRow(ScheduleRun);

impl Record for RunRow {
    fn key(&self) -> u64 {
        ui::record_key(self.0.id)
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("Started", 130., |row: &Self| ui::moment(row.0.started)),
            RecordColumn::new("Result", 110., |row: &Self| state_name(row.0.state).into())
                .draw(|row, cx| state_view(row.0.state, cx)),
            RecordColumn::new("Took", 80., |row: &Self| took(&row.0)),
            RecordColumn::new("What happened", 220., |row: &Self| row.0.summary.clone()),
            RecordColumn::new("Started by", 90., |row: &Self| {
                match row.0.by_hand {
                    true => "You",
                    false => "Schedule",
                }
                .into()
            }),
        ]
    }
}

pub struct SchedulePage {
    scheduler: Entity<Scheduler>,
    /// Of the job that is selected.
    runs: RecordTable<RunRow>,
    selected: Option<Uuid>,
    reading: Task<()>,
    /// Goes on for as long as the page is drawn.
    looking: Option<Task<()>>,
    list: ScrollHandle,
    focus: FocusHandle,
}

impl EventEmitter<DocumentEvent> for SchedulePage {}

impl Document for SchedulePage {
    const KIND: &'static str = "schedule";

    fn open(_: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let scheduler = scheduler(cx);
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
            runs,
            selected: None,
            reading: Task::ready(()),
            looking: None,
            list: ScrollHandle::new(),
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

/// What can be done with a job, apart from what has a button.
fn others(job: &Schedule) -> Vec<Entry> {
    let (id, is_paused, deleted) = (job.id, job.is_paused, job.clone());
    vec![
        Entry::new(
            if is_paused { "Go on" } else { "Pause" },
            "2 job",
            move |_, cx| {
                pause(id, !is_paused, cx);
            },
        ),
        Entry::new("Delete…", "3 delete", move |window, cx| {
            delete(deleted.clone(), window, cx);
        })
        .danger(),
    ]
}

fn job_menu(job: &Schedule, cx: &mut App) -> Vec<Entry> {
    let (id, edited) = (job.id, job.clone());
    let scheduler = scheduler(cx).read(cx);
    let has_failed = matches!(scheduler.last.get(&id), Some(run) if run.state == RunState::Failed);
    let title = if has_failed { "Try again" } else { "Run now" };
    let run = (!scheduler.is_running(id))
        .then(|| Entry::new(title, "1 run", move |_, cx| run_now(id, cx)));
    let edit = Entry::new("Edit…", "2 job", move |window, cx| {
        editor::show(edited.clone(), window, cx);
    });
    run.into_iter().chain([edit]).chain(others(job)).collect()
}

fn run_now(id: Uuid, cx: &mut App) {
    scheduler(cx).update(cx, |scheduler, cx| scheduler.run_now(id, cx));
}

fn pause(id: Uuid, is_paused: bool, cx: &mut App) {
    scheduler(cx).update(cx, |scheduler, cx| scheduler.pause(id, is_paused, cx));
}

fn delete(job: Schedule, window: &mut Window, cx: &mut App) {
    let title = format!("Delete “{}”?", job.plan.name);
    ui::open_dialog(window, cx, move |dialog, _, _| {
        let id = job.id;
        dialog
            .title(title.clone())
            .w(px(440.))
            .child(
                "It doesn't run any more, and its history goes away. The files that it wrote stay.",
            )
            .footer(ui::danger_footer("delete-job", "Delete"))
            .on_ok(move |_, _, cx| {
                scheduler(cx).update(cx, |scheduler, cx| scheduler.delete(id, cx));
                true
            })
    });
    ui::hold_focus(window, cx);
}

impl SchedulePage {
    fn show_jobs(&mut self, cx: &mut Context<Self>) {
        let jobs = &self.scheduler.read(cx).jobs;
        if !jobs.iter().any(|job| Some(job.id) == self.selected) {
            self.selected = jobs.first().map(|job| job.id);
        }
        self.read_runs(cx);
        cx.notify();
    }

    fn select(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.selected != Some(id) {
            self.selected = Some(id);
            self.runs.set_rows(Vec::new(), cx);
            self.runs.update(cx, |runs, cx| runs.clear_selection(cx));
            self.read_runs(cx);
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let jobs = &self.scheduler.read(cx).jobs;
        let at = jobs.iter().position(|job| Some(job.id) == self.selected);
        let last = jobs.len().saturating_sub(1);
        let ix = at.map_or(0, |at| at.saturating_add_signed(by).min(last));
        if let Some(id) = jobs.get(ix).map(|job| job.id) {
            self.list.scroll_to_item(ix);
            self.select(id, cx);
        }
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
        let id = job.as_ref().map(|job| job.id).unwrap_or_default();
        let has_failed = scheduler
            .last
            .get(&id)
            .is_some_and(|run| run.state == RunState::Failed);
        let edited = job.clone();
        ui::bar()
            .child(
                ui::primary_button("new", "New job")
                    .icon(IconName::Plus)
                    .on_click(|_, window, cx| super::new_job(window, cx)),
            )
            .child(ui::gap())
            .children(job.map(|job| {
                h_flex()
                    .gap(size(6.))
                    .child(
                        ui::plain_button("run", if has_failed { "Try again" } else { "Run now" })
                            .icon(IconName::Play)
                            .disabled(is_running)
                            .on_click(move |_, _, cx| run_now(id, cx)),
                    )
                    .child(
                        ui::plain_button("edit", "Edit…")
                            .icon(IconName::Pencil)
                            .on_click(move |_, window, cx| {
                                if let Some(job) = edited.clone() {
                                    editor::show(job, window, cx);
                                }
                            }),
                    )
                    .child(ui::menus::more_button("more", move |_, _| others(&job), cx))
            }))
    }

    fn card(&self, job: &Schedule, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let look = *cx.look();
        let id = job.id;
        let scheduler = self.scheduler.read(cx);
        let last = scheduler.last.get(&id);
        let is_selected = self.selected == Some(id);
        // `quiet` can't be read on the one that is selected.
        let quiet = if is_selected { look.text } else { look.quiet };
        let next: SharedString = match (job.is_paused, scheduler.next(job)) {
            (true, _) => "Paused".into(),
            (false, Some(next)) => ui::moment(next).into(),
            (false, None) => "Only by hand".into(),
        };
        let has_next = !job.is_paused && scheduler.next(job).is_some();
        let (icon, color) = match last {
            _ if job.is_paused => (IconName::Pause, look.quiet),
            Some(run) => (state_icon(run.state), state_color(run.state, cx)),
            None => (IconName::Clock, look.quiet),
        };
        let last = match last {
            Some(run) => format!("{}, {}", state_name(run.state), ui::moment(run.started)),
            None => "Not run yet".into(),
        };
        let (edited, menu_job) = (job.clone(), job.clone());
        let name = SharedString::from(job.plan.name.clone());
        h_flex()
            .id(("job", id.as_u128() as u64))
            .test_support()
            .role(Role::ListItem)
            .aria_label(format!("{name}, {last}"))
            .aria_selected(is_selected)
            .flex_shrink_0()
            .w_full()
            .px(size(14.))
            .py(size(12.))
            .gap(size(14.))
            .rounded(size(16.))
            .body()
            .bg(if is_selected {
                look.chosen
            } else {
                look.window
            })
            .when(!is_selected, |this| {
                this.hover(move |this| this.bg(look.raised))
            })
            .child(
                h_flex()
                    .size(size(36.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded(size(12.))
                    .bg(look.field)
                    .child(Icon::new(icon).size(size(18.)).text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .title_font()
                            .text_size(size(14.))
                            .truncate()
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(quiet)
                            .child(job.plan.when.describe()),
                    ),
            )
            .child(
                v_flex()
                    .flex_shrink_0()
                    .items_end()
                    .when(has_next, |this| {
                        this.child(div().small_text().text_color(quiet).child("Next"))
                    })
                    .child(next),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.select(id, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| this.select(id, cx)),
            )
            .on_click(move |event, window, cx| {
                if event.click_count() == 2 {
                    editor::show(edited.clone(), window, cx);
                }
            })
            .context_menu(move |menu, window, cx| {
                ui::menus::fill(menu, job_menu(&menu_job, cx), window, cx)
            })
    }

    fn details(&self, job: &Schedule, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.look().quiet;
        let lines = describe(&job.plan);
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .px(size(20.))
            .pt(size(4.))
            .pb(size(14.))
            .gap(size(10.))
            .border_l_1()
            .border_color(cx.look().line)
            .child(
                div()
                    .flex_shrink_0()
                    .page_title()
                    .truncate()
                    .child(job.plan.name.clone()),
            )
            .child(
                v_flex()
                    .id("does")
                    .flex_shrink_0()
                    .max_h(size(100.))
                    .overflow_y_scroll()
                    .gap(size(2.))
                    .body()
                    .text_color(quiet)
                    .children(lines),
            )
            .child(div().flex_shrink_0().part_title().child("Past runs"))
            .child(
                parts::sheet(cx)
                    .flex_1()
                    .min_h_0()
                    .child(record_view(&self.runs, "Runs")),
            )
            .child(self.log(cx))
    }

    /// What the run that is selected said, or the last one.
    fn log(&self, cx: &App) -> impl IntoElement + use<> {
        let look = *cx.look();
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
            .flex_1()
            .min_h_0()
            .gap(size(6.))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .min_h(size(30.))
                    .justify_between()
                    .child(div().part_title().child(title))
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
                    .px(size(14.))
                    .py(size(10.))
                    .rounded(size(12.))
                    .bg(look.field)
                    .font_family(cx.theme().mono_font_family.clone())
                    .small_text()
                    .line_height(relative(1.6))
                    .children(lines),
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
        let scheduler = self.scheduler.read(cx);
        let (problem, hint) = (scheduler.problem.clone(), scheduler.hint.clone());
        let is_empty = scheduler.jobs.is_empty();
        let is_ready = scheduler.is_ready;
        let page = v_flex()
            .key_context("Schedule Tree")
            .size_full()
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.step(1, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let keys = &event.keystroke;
                // The table of runs has keys of its own.
                if keys.key == "enter"
                    && !keys.modifiers.modified()
                    && this.focus.is_focused(window)
                    && let Some(job) = this.job(cx).cloned()
                {
                    editor::show(job, window, cx);
                    cx.stop_propagation();
                }
            }));
        if is_empty {
            return page.when(is_ready, |page| {
                page.child(
                    ui::empty(
                        Scene::Sleep,
                        "Nothing is scheduled",
                        "Backups, exports, imports, and SQL can run by themselves, also while \
                         Otterbase is closed. Every form for them has a button “Schedule…”.",
                    )
                    .child(
                        ui::primary_button("first", "New job")
                            .icon(IconName::Plus)
                            .on_click(|_, window, cx| super::new_job(window, cx)),
                    ),
                )
            });
        }
        let banner = match (problem, hint) {
            (Some(problem), _) => Some(ui::banner(problem, true, cx)),
            (None, Some(hint)) => Some(ui::banner(hint, false, cx)),
            (None, None) => None,
        };
        let jobs = scheduler.jobs.clone();
        let cards: Vec<_> = jobs
            .iter()
            .map(|job| self.card(job, cx).into_any_element())
            .collect();
        let details = self.job(cx).cloned();
        let details = details.map(|job| self.details(&job, cx).into_any_element());
        page.child(self.toolbar(cx)).children(banner).child(
            h_flex()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .child(
                    v_flex()
                        .id("jobs")
                        .role(Role::List)
                        .aria_label("Scheduled jobs")
                        .w(size(470.))
                        .flex_shrink_0()
                        .px(size(12.))
                        .pb(size(12.))
                        .gap(size(6.))
                        .overflow_y_scroll()
                        .track_scroll(&self.list)
                        .children(cards),
                )
                .children(details),
        )
    }
}
