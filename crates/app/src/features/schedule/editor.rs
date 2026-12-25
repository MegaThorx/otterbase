//! The dialog for a job: when it runs, what it does, and who hears of it.

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex,
        input::{Editor, EditorState, InputEvent, InputState},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use jiff::ZonedDateTime;
use otterbase_core::{
    ConnectionProfile, Environment, Remember,
    mail::read_addresses,
    schedule::{Attach, Clock, DAYS, MailRule, MailWhen, Plan, Step, TOKENS, When, fill_name},
    transfer::{ExportFormat, IfExists, Job, RunSql, Running, Sql, Target},
};
use otterbase_store::Schedule;
use uuid::Uuid;

use super::{mail, scheduler::scheduler};
use crate::{
    features::transfer::parts::{self, PathEvent, PathField, Pick, hint, input, row},
    guard,
    schedule::Work,
    state::State,
    ui::{self, ActiveLook as _, Choice, Letters as _, NoteKind, size},
};

/// For tests, which can't click on what has no place on a screen.
#[cfg(test)]
pub mod testing {
    use super::*;

    pub struct Opened(Entity<JobForm>);

    pub fn open(schedule: Schedule, window: &mut Window, cx: &mut App) -> Opened {
        Opened(super::open("Test", schedule, Vec::new(), window, cx))
    }

    impl Opened {
        pub fn submit(&self, window: &mut Window, cx: &mut App) {
            self.0.update(cx, |form, cx| form.submit(window, cx));
        }

        pub fn is_checking(&self, cx: &App) -> bool {
            self.0.read(cx).checking.is_some()
        }

        pub fn error(&self, cx: &App) -> Option<SharedString> {
            self.0.read(cx).error.clone()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Minutes,
    Daily,
    Weekly,
    Monthly,
    Cron,
}

/// What becomes of the rows that SQL returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rows {
    Nothing,
    Csv,
    Json,
    Excel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Text,
    File,
}

struct SqlForm {
    connection: Choice<Uuid>,
    origin: Choice<Origin>,
    text: Entity<EditorState>,
    file: Entity<PathField>,
    result: Choice<Rows>,
}

struct StepForm {
    step: Step,
    /// Where the file goes.
    target: Entity<PathField>,
    keeps: bool,
    keep: Entity<InputState>,
    /// Only SQL can be changed here. The rest comes from its own dialog.
    sql: Option<SqlForm>,
    _changes: Vec<Subscription>,
}

struct JobForm {
    id: Uuid,
    is_paused: bool,
    /// Another job to add the new step to.
    into: Option<Choice<Option<Uuid>>>,
    name: Entity<InputState>,
    kind: Choice<Kind>,
    minutes: Entity<InputState>,
    at: Entity<InputState>,
    days: [bool; 7],
    day: Entity<InputState>,
    cron: Entity<InputState>,
    catch_up: bool,
    steps: Vec<StepForm>,
    go_on: bool,
    mail: Choice<Option<MailWhen>>,
    to: Entity<InputState>,
    attach: bool,
    error: Option<SharedString>,
    /// Looks at what the steps do before they are saved.
    checking: Option<Task<()>>,
    dialog: Option<gpui_kit::component::dialog::DialogId>,
    _changes: Vec<Subscription>,
}

/// A step that runs SQL and keeps nothing of what it returns.
pub fn sql_job(sql: String) -> Job {
    Job::RunSql(RunSql {
        sql: Sql::Text(sql),
        format: ExportFormat::Csv(Default::default()),
        target: Target::Stdout,
        if_exists: IfExists::Fail,
        transaction: false,
    })
}

/// A new job, with this step if there is one.
pub fn show_new(step: Option<Step>, window: &mut Window, cx: &mut App) {
    let jobs = scheduler(cx).read(cx).jobs.clone();
    let name = step
        .as_ref()
        .map_or("New job".to_owned(), |step| match step.job {
            Job::Backup(_) => format!("Back up {}", step.connection_name),
            _ => format!("{} ({})", step.title(), step.connection_name),
        });
    let is_new_step = step.is_some();
    let schedule = Schedule {
        id: Uuid::new_v4(),
        plan: Plan {
            name,
            when: When::Daily {
                at: Clock::new(3, 0),
            },
            catch_up: true,
            steps: step.into_iter().collect(),
            go_on: false,
            mail: None,
        },
        is_paused: false,
    };
    let others = match is_new_step {
        true => jobs,
        false => Vec::new(),
    };
    open("Schedule a job", schedule, others, window, cx);
}

pub fn show(schedule: Schedule, window: &mut Window, cx: &mut App) {
    open("Scheduled job", schedule, Vec::new(), window, cx);
}

fn open(
    title: &'static str,
    schedule: Schedule,
    others: Vec<Schedule>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<JobForm> {
    let form = cx.new(|cx| JobForm::new(schedule, others, window, cx));
    let shown = form.clone();
    let submitted = form.clone();
    let drawer = ui::Drawer::new(title, move |_, _| shown.clone())
        .width(920.)
        .stays()
        .buttons(|_, _| ui::drawer_buttons("Save"))
        // It closes itself once everything was looked at.
        .on_ok(move |window, cx| {
            submitted.update(cx, |form, cx| form.submit(window, cx));
            false
        });
    let id = ui::open_drawer(drawer, window, cx);
    form.update(cx, |form, cx| {
        form.dialog = Some(id);
        form.name.update(cx, |name, cx| {
            name.focus(window, cx);
            name.select_all(window, cx);
        });
    });
    ui::hold_focus(window, cx);
    form
}

fn field(
    text: impl Into<SharedString>,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let text = text.into();
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(text)
    })
}

fn choice<T: Clone + PartialEq + 'static>(
    options: impl IntoIterator<Item = (T, SharedString)>,
    selected: T,
    window: &mut Window,
    cx: &mut App,
) -> Choice<T> {
    let choice = Choice::new(options, window, cx);
    choice.select(selected, window, cx);
    choice
}

/// Those a job can use.
fn saved_connections(cx: &App) -> Vec<ConnectionProfile> {
    let connections = State::global(cx).connections.read(cx);
    let profiles = connections.profiles().filter(|profile| {
        connections.base(profile.id) == profile.id && !connections.is_temporary(profile.id)
    });
    profiles.cloned().collect()
}

impl StepForm {
    fn new(step: Step, window: &mut Window, cx: &mut Context<JobForm>) -> Self {
        let target =
            cx.new(|cx| PathField::new("File", Pick::Save, "~/report-{date}.csv", window, cx));
        if let Some(path) = step.target() {
            let input = target.read(cx).input().clone();
            parts::set(&input, path.display().to_string(), window, cx);
        }
        let mut changes = vec![cx.subscribe(&target, |this, _, _: &PathEvent, cx| {
            this.error = None;
            cx.notify();
        })];
        let sql = match &step.job {
            Job::RunSql(job) => {
                let form = SqlForm::new(&step, job, window, cx);
                changes.push(cx.observe(form.origin.state(), |_, _, cx| cx.notify()));
                changes.push(cx.observe(form.result.state(), |_, _, cx| cx.notify()));
                changes.push(cx.observe(form.connection.state(), |_, _, cx| cx.notify()));
                Some(form)
            }
            _ => None,
        };
        Self {
            keeps: step.keep.is_some(),
            keep: field(step.keep.unwrap_or(7).to_string(), "7", window, cx),
            target,
            step,
            sql,
            _changes: changes,
        }
    }

    fn has_target(&self, cx: &App) -> bool {
        match &self.sql {
            Some(sql) => sql.result.value(cx).unwrap_or(Rows::Nothing) != Rows::Nothing,
            None => self.step.target().is_some(),
        }
    }

    fn connection(&self, cx: &App) -> Uuid {
        let chosen = self.sql.as_ref().and_then(|sql| sql.connection.value(cx));
        chosen.unwrap_or(self.step.connection)
    }

    /// The step as it is on the screen.
    fn read(&self, cx: &App) -> Result<Step, SharedString> {
        let mut step = self.step.clone();
        let target = self.target.read(cx).path(cx);
        if let Some(form) = &self.sql {
            step.connection = self.connection(cx);
            let sql = match form.origin.value(cx).unwrap_or(Origin::Text) {
                Origin::Text => Sql::Text(form.text.read(cx).value().to_string()),
                Origin::File => match form.file.read(cx).path(cx) {
                    Some(path) => Sql::File(path),
                    None => return Err("Enter the file with the SQL.".into()),
                },
            };
            if matches!(&sql, Sql::Text(text) if text.trim().is_empty()) {
                return Err("Enter some SQL.".into());
            }
            let result = form.result.value(cx).unwrap_or(Rows::Nothing);
            if let Job::RunSql(job) = &mut step.job {
                job.sql = sql;
                // Keeps the details of a format that didn't change.
                job.format = match (result, &job.format) {
                    (Rows::Json, format @ ExportFormat::Json(_))
                    | (Rows::Csv, format @ ExportFormat::Csv(_))
                    | (Rows::Excel, format @ ExportFormat::Excel(_)) => format.clone(),
                    (Rows::Json, _) => ExportFormat::Json(Default::default()),
                    (Rows::Excel, _) => ExportFormat::Excel(Default::default()),
                    _ => ExportFormat::Csv(Default::default()),
                };
                job.target = match (result, &target) {
                    (Rows::Nothing, _) => Target::Stdout,
                    (_, Some(path)) => Target::File(path.clone()),
                    (_, None) => return Err("Enter a file for the result.".into()),
                };
            }
        } else if self.step.target().is_some() {
            step.set_target(target.ok_or("Enter where the file goes.")?);
        }
        let keep = parts::text(&self.keep, cx).and_then(|text| text.parse().ok());
        step.keep = match self.keeps && self.has_target(cx) {
            true => Some(keep.ok_or("Enter how many files to keep.")?),
            false => None,
        };
        let connections = State::global(cx).connections.read(cx);
        if let Some(profile) = connections.profile(step.connection) {
            step.connection_name = profile.name.clone();
        }
        Ok(step)
    }
}

impl SqlForm {
    fn new(step: &Step, job: &RunSql, window: &mut Window, cx: &mut Context<JobForm>) -> Self {
        let mut connections: Vec<(Uuid, SharedString)> = saved_connections(cx)
            .into_iter()
            .map(|profile| (profile.id, profile.name.into()))
            .collect();
        if !connections.iter().any(|(id, _)| *id == step.connection) {
            let gone = format!("{} (deleted)", step.connection_name);
            connections.insert(0, (step.connection, gone.into()));
        }
        let (origin, text, path) = match &job.sql {
            Sql::Text(text) => (Origin::Text, text.clone(), None),
            Sql::File(path) => (Origin::File, String::new(), Some(path)),
        };
        let file = cx.new(|cx| PathField::new("SQL file", Pick::Open, "~/nightly.sql", window, cx));
        if let Some(path) = path {
            let input = file.read(cx).input().clone();
            parts::set(&input, path.display().to_string(), window, cx);
        }
        let result = match (&job.target, &job.format) {
            (Target::Stdout, _) => Rows::Nothing,
            (_, ExportFormat::Json(_)) => Rows::Json,
            (_, ExportFormat::Excel(_)) => Rows::Excel,
            _ => Rows::Csv,
        };
        let origins = [
            (Origin::Text, "Written here".into()),
            (Origin::File, "In a file, read each time".into()),
        ];
        let results = [
            (Rows::Nothing, "Keep nothing".into()),
            (Rows::Csv, "CSV file".into()),
            (Rows::Json, "JSON file".into()),
            (Rows::Excel, "Excel file".into()),
        ];
        Self {
            connection: choice(connections, step.connection, window, cx),
            origin: choice(origins, origin, window, cx),
            text: cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("sql")
                    .line_number(false)
                    .default_value(text)
            }),
            file,
            result: choice(results, result, window, cx),
        }
    }
}

/// What a protected step is about to do, for the question about it.
struct Question {
    connection: Uuid,
    shown: String,
    counted: String,
    mark: String,
}

impl JobForm {
    fn new(
        schedule: Schedule,
        others: Vec<Schedule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let plan = schedule.plan;
        let clock = |at: &Clock| at.to_string();
        let (mut minutes, mut at, mut days, mut day, mut cron) = (
            "15".to_owned(),
            "03:00".to_owned(),
            [true, true, true, true, true, false, false],
            "1".to_owned(),
            "0 3 * * *".to_owned(),
        );
        let kind = match &plan.when {
            When::Minutes(every) => {
                minutes = every.to_string();
                Kind::Minutes
            }
            When::Daily { at: time } => {
                at = clock(time);
                Kind::Daily
            }
            When::Weekly {
                days: named,
                at: time,
            } => {
                at = clock(time);
                days = std::array::from_fn(|ix| named.contains(&(ix as u8)));
                Kind::Weekly
            }
            When::Monthly {
                day: named,
                at: time,
            } => {
                (at, day) = (clock(time), named.to_string());
                Kind::Monthly
            }
            When::Cron(text) => {
                cron = text.clone();
                Kind::Cron
            }
        };
        let kinds = [
            (Kind::Minutes, "Every few minutes".into()),
            (Kind::Daily, "Every day".into()),
            (Kind::Weekly, "On days of the week".into()),
            (Kind::Monthly, "Every month".into()),
            (Kind::Cron, "As cron writes it".into()),
        ];
        let kind = choice(kinds, kind, window, cx);
        let whens = [
            (None, "Never".into()),
            (Some(MailWhen::Failure), "If it fails".into()),
            (Some(MailWhen::Success), "If it works".into()),
            (Some(MailWhen::Always), "Always".into()),
        ];
        let rule = plan.mail.as_ref();
        let mail = choice(whens, rule.map(|rule| rule.when), window, cx);
        let to = rule.map_or(String::new(), |rule| rule.to.join(", "));
        let into = (!others.is_empty()).then(|| {
            let new = std::iter::once((None, "A new job".into()));
            let others = others.iter();
            let others = others.map(|job| (Some(job.id), job.plan.name.clone().into()));
            Choice::new(new.chain(others), window, cx)
        });
        let mut this = Self {
            id: schedule.id,
            is_paused: schedule.is_paused,
            name: field(plan.name, "Nightly backup", window, cx),
            minutes: field(minutes, "15", window, cx),
            at: field(at, "03:00", window, cx),
            days,
            day: field(day, "1", window, cx),
            cron: field(cron, "0 3 * * *", window, cx),
            catch_up: plan.catch_up,
            steps: Vec::new(),
            go_on: plan.go_on,
            to: field(to, "you@example.com, team@example.com", window, cx),
            attach: rule.is_none_or(|rule| rule.attach == Attach::Files),
            error: None,
            checking: None,
            dialog: None,
            _changes: Vec::new(),
            into,
            kind,
            mail,
        };
        let mut changes = vec![
            cx.observe(this.kind.state(), |_, _, cx| cx.notify()),
            cx.observe(this.mail.state(), |_, _, cx| cx.notify()),
        ];
        for input in [
            &this.name,
            &this.minutes,
            &this.at,
            &this.day,
            &this.cron,
            &this.to,
        ] {
            changes.push(cx.subscribe(input, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.error = None;
                    cx.notify();
                }
            }));
        }
        this._changes = changes;
        let steps = plan.steps.into_iter();
        this.steps = steps.map(|step| StepForm::new(step, window, cx)).collect();
        this
    }

    fn when(&self, cx: &App) -> Result<When, SharedString> {
        let at = || {
            let at = parts::text(&self.at, cx).and_then(|text| Clock::parse(&text));
            at.ok_or_else(|| SharedString::from("Write the time as in 03:00 or 18:30."))
        };
        let number = |input, problem: &'static str| {
            let number = parts::text(input, cx).and_then(|text| text.parse().ok());
            number.ok_or_else(|| SharedString::from(problem))
        };
        let when = match self.kind.value(cx).unwrap_or(Kind::Daily) {
            Kind::Minutes => {
                When::Minutes(number(&self.minutes, "Choose from 1 to 1440 minutes.")?)
            }
            Kind::Daily => When::Daily { at: at()? },
            Kind::Weekly => When::Weekly {
                days: (0..7).filter(|day| self.days[*day as usize]).collect(),
                at: at()?,
            },
            Kind::Monthly => When::Monthly {
                day: number(&self.day, "Choose a day from 1 to 31.")?
                    .try_into()
                    .unwrap_or(0),
                at: at()?,
            },
            Kind::Cron => When::Cron(parts::text(&self.cron, cx).unwrap_or_default()),
        };
        when.times().map_err(SharedString::from)?;
        Ok(when)
    }

    fn plan(&self, cx: &App) -> Result<Plan, SharedString> {
        let to = || read_addresses(&self.to.read(cx).value()).map_err(SharedString::from);
        let mail = match self.mail.value(cx).flatten() {
            Some(when) => Some(MailRule {
                when,
                to: to()?,
                attach: match self.attach {
                    true => Attach::Files,
                    false => Attach::Nothing,
                },
            }),
            None => None,
        };
        let plan = Plan {
            name: parts::text(&self.name, cx).unwrap_or_default(),
            when: self.when(cx)?,
            catch_up: self.catch_up,
            steps: self
                .steps
                .iter()
                .map(|step| step.read(cx))
                .collect::<Result<_, _>>()?,
            go_on: self.go_on,
            mail,
        };
        match plan.problem() {
            Some(problem) => Err(problem.into()),
            None => Ok(plan),
        }
    }

    /// Looks at the steps that may change something protected, asks the user,
    /// and saves the job.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.checking.is_some() {
            return;
        }
        cx.notify();
        let plan = match self.plan(cx) {
            Ok(plan) => plan,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        self.error = None;
        self.checking = Some(cx.spawn_in(window, async move |this, cx| {
            let checked = agree(plan, cx).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.checking = None;
                match checked {
                    Ok(plan) => this.save(plan, window, cx),
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        }));
    }

    fn save(&mut self, plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        let into = self.into.as_ref().and_then(|into| into.value(cx).flatten());
        let scheduler = scheduler(cx);
        let job = match into {
            None => Schedule {
                id: self.id,
                plan,
                is_paused: self.is_paused,
            },
            Some(id) => {
                let jobs = &scheduler.read(cx).jobs;
                let Some(mut job) = jobs.iter().find(|job| job.id == id).cloned() else {
                    self.error = Some("That job was deleted.".into());
                    return;
                };
                job.plan.steps.extend(plan.steps);
                job
            }
        };
        scheduler.update(cx, |scheduler, cx| scheduler.save(&job, cx));
        if let Some(dialog) = self.dialog {
            window.defer(cx, move |window, cx| {
                window.close_dialog_by_id(dialog, cx);
                // The user sees that it is there, and when it runs.
                crate::shell::show_single::<super::page::SchedulePage>(window, cx);
            });
        }
    }

    fn is_new_job(&self, cx: &App) -> bool {
        let into = self.into.as_ref();
        into.is_none_or(|into| into.value(cx).flatten().is_none())
    }

    fn add_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.steps.last().map(|step| step.connection(cx));
        let active = State::global(cx).connections.read(cx).active();
        let saved = saved_connections(cx);
        let wanted = last.or(active);
        let profile = saved.iter().find(|profile| Some(profile.id) == wanted);
        let Some(profile) = profile.or(saved.first()) else {
            self.error = Some("Save a connection first.".into());
            return cx.notify();
        };
        let step = Step {
            id: Uuid::new_v4(),
            connection: profile.id,
            connection_name: profile.name.clone(),
            job: sql_job(String::new()),
            keep: None,
            agreed: None,
        };
        let form = StepForm::new(step, window, cx);
        if let Some(sql) = &form.sql {
            sql.text.update(cx, |text, cx| text.focus(window, cx));
        }
        self.steps.push(form);
        self.error = None;
        cx.notify();
    }

    fn when_fields(&self, cx: &mut Context<Self>) -> Div {
        let kind = self.kind.value(cx).unwrap_or(Kind::Daily);
        let short = |state: &Entity<InputState>, label: &'static str| {
            div()
                .w(size(90.))
                .child(ui::field(state, cx).aria_label(label))
        };
        let words = match self.when(cx) {
            Ok(when) => {
                let mut now = ZonedDateTime::now();
                let mut next = Vec::new();
                while next.len() < 3
                    && let Some(time) = when.next(&now)
                {
                    next.push(time.strftime("%a %-d %b, %H:%M").to_string());
                    now = time;
                }
                format!("Next: {}", next.join(" · "))
            }
            Err(problem) => problem.to_string(),
        };
        v_flex()
            .gap(size(8.))
            .child(row("Runs", self.kind.field("Runs")))
            .when(kind == Kind::Minutes, |this| {
                this.child(row("Minutes", short(&self.minutes, "Minutes")))
            })
            .when(kind == Kind::Weekly, |this| {
                let days = (0..7).map(|ix| {
                    let look = *cx.look();
                    let is_on = self.days[ix];
                    h_flex()
                        .id(("day", ix))
                        .test_support()
                        .role(Role::CheckBox)
                        .aria_label(DAYS[ix])
                        .aria_toggled(is_on.into())
                        .tab_index(0)
                        .flex_1()
                        .h(size(32.))
                        .justify_center()
                        .rounded(size(11.))
                        .title_font()
                        .text_size(size(12.5))
                        .map(|day| match is_on {
                            true => day.bg(look.accent).text_color(look.on_accent),
                            false => day.bg(look.raised).hover(move |day| day.bg(look.chosen)),
                        })
                        .focus_visible(move |day| day.border_2().border_color(look.text))
                        .child(&DAYS[ix][..2])
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.days[ix] = !this.days[ix];
                            this.error = None;
                            cx.notify();
                        }))
                });
                this.child(row("Days", h_flex().gap(size(3.)).children(days)))
            })
            .when(kind == Kind::Monthly, |this| {
                let hint = parts::note("31 is always the last day", cx);
                let day = h_flex()
                    .gap(size(8.))
                    .child(short(&self.day, "Day"))
                    .child(hint);
                this.child(row("Day", day))
            })
            .when(kind == Kind::Cron, |this| {
                this.child(input("Fields", &self.cron))
                    .child(hint("Minute, hour, day, month, day of the week", cx))
            })
            .when(
                matches!(kind, Kind::Daily | Kind::Weekly | Kind::Monthly),
                |this| this.child(row("Time", short(&self.at, "Time"))),
            )
            .child(hint(words, cx))
            .child(parts::indented(
                ui::checkbox("catch-up", "Make up for it if the computer was off")
                    .checked(self.catch_up)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.catch_up = *checked;
                        cx.notify();
                    })),
            ))
    }

    fn mail_fields(&self, cx: &mut Context<Self>) -> Div {
        let sends = self.mail.value(cx).flatten().is_some();
        let has_server = mail::is_set_up(cx);
        v_flex()
            .gap(size(8.))
            .child(parts::heading("Mail").mt(size(8.)))
            .child(row("Send", self.mail.field("Send a mail")))
            .when(sends, |this| {
                this.child(input("To", &self.to)).child(parts::indented(
                    ui::checkbox("attach", "Attach the files")
                        .checked(self.attach)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.attach = *checked;
                            cx.notify();
                        })),
                ))
            })
            .when(sends && !has_server, |this| {
                this.child(hint("No mail server is set up yet.", cx))
                    .child(parts::indented(
                        ui::plain_button("set-up-mail", "Set up mail…")
                            .on_click(|_, window, cx| mail::show(window, cx)),
                    ))
            })
    }

    fn step_view(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let form = &self.steps[ix];
        let look = *cx.look();
        let count = self.steps.len();
        let button = |id: &'static str, icon: IconName, label: &'static str| {
            ui::icon_button((id, ix), icon, label, cx)
        };
        let id = form.connection(cx);
        let connections = State::global(cx).connections.read(cx);
        let profile = connections.profile(id);
        let warning = match profile {
            None => Some(format!(
                "The connection “{}” was deleted.",
                form.step.connection_name
            )),
            Some(profile) if profile.remember != Remember::Keychain => Some(format!(
                "“{}” doesn't keep its password in the keychain. The job only works if the server \
                 wants none.",
                profile.name
            )),
            _ => None,
        };
        let tag = profile.and_then(|profile| ui::environment_tag(profile.environment, cx));
        let title = match (&form.sql, form.step.connection_name.as_str()) {
            (Some(_), _) | (_, "") => form.step.title(),
            (None, name) => format!("{} on {name}", form.step.title()),
        };
        // The order only matters if there are more.
        let title = match count {
            1 => title,
            _ => format!("{}. {title}", ix + 1),
        };
        let icon = match form.sql {
            Some(_) => IconName::SquareTerminal,
            None => IconName::ArrowLeftRight,
        };
        let header = h_flex()
            .gap(size(8.))
            .child(Icon::new(icon).size(size(17.)).text_color(look.rows))
            .child(div().min_w_0().truncate().part_title().child(title))
            .children(tag)
            .child(div().flex_1())
            .when(count > 1, |this| {
                this.child(
                    button("up", IconName::ArrowUp, "Earlier")
                        .disabled(ix == 0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.steps.swap(ix, ix - 1);
                            cx.notify();
                        })),
                )
                .child(
                    button("down", IconName::ArrowDown, "Later")
                        .disabled(ix + 1 == count)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.steps.swap(ix, ix + 1);
                            cx.notify();
                        })),
                )
            })
            .child(
                button("remove", IconName::Trash, "Remove this step").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.steps.remove(ix);
                        this.error = None;
                        cx.notify();
                    },
                )),
            );
        v_flex()
            .id(("step", form.step.id.as_u128() as u64))
            .flex_shrink_0()
            .p(size(16.))
            .gap(size(10.))
            .rounded(size(16.))
            .bg(look.window)
            .child(header)
            .children(
                form.step
                    .details()
                    .map(|details| div().body().text_color(look.quiet).child(details)),
            )
            .children(form.sql.as_ref().map(|sql| self.sql_fields(sql, cx)))
            .when(form.has_target(cx), |this| {
                this.child(target_fields(form, ix, cx))
            })
            .children(
                warning.map(|warning| ui::note(NoteKind::Warning, warning, cx).bg(look.field)),
            )
    }

    fn sql_fields(&self, sql: &SqlForm, cx: &App) -> Div {
        let is_text = sql.origin.value(cx).unwrap_or(Origin::Text) == Origin::Text;
        v_flex()
            .gap(size(8.))
            .child(row("Connection", sql.connection.field("Connection")))
            .child(row("SQL", sql.origin.field("Where the SQL is")))
            .child(match is_text {
                true => div()
                    .rounded(size(12.))
                    .bg(cx.look().field)
                    .p(size(4.))
                    .child(
                        Editor::new(&sql.text)
                            .bordered(false)
                            .bg(cx.look().field)
                            .h(size(130.))
                            .aria_label("SQL"),
                    )
                    .into_any_element(),
                false => row("SQL file", sql.file.clone()).into_any_element(),
            })
            .child(row("Its rows", sql.result.field("Its rows")))
    }
}

fn target_fields(form: &StepForm, ix: usize, cx: &mut Context<JobForm>) -> Div {
    let path = form.target.read(cx).path(cx);
    let has_token = path.as_ref().is_some_and(|path| {
        let path = path.to_string_lossy();
        TOKENS.iter().any(|(token, _)| path.contains(token))
    });
    let name = path.map(|path| fill_name(&path, &ZonedDateTime::now()));
    let name = name
        .as_deref()
        .and_then(|path: &std::path::Path| Some(path.file_name()?.to_string_lossy().into_owned()));
    let words = match (has_token, name) {
        (true, Some(name)) => format!("Now it would be {name}"),
        (false, Some(_)) => {
            "Each run replaces the file of the one before. {date} and {time} in the name keep them \
             apart."
                .into()
        }
        (_, None) => "The name can have {date}, {time}, {weekday}, and more.".into(),
    };
    v_flex()
        .gap(size(8.))
        .child(row("File", form.target.clone()))
        .child(hint(words, cx))
        .child(parts::indented(
            h_flex()
                .gap(size(8.))
                .child(
                    div().id(("keep-row", ix)).child(
                        ui::checkbox("keep", "Delete old files of this job. Keep the last")
                            .checked(form.keeps)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                this.steps[ix].keeps = *checked;
                                cx.notify();
                            })),
                    ),
                )
                .child(
                    div().w(size(64.)).child(
                        ui::field(&form.keep, cx)
                            .disabled(!form.keeps)
                            .aria_label("How many files to keep"),
                    ),
                ),
        ))
}

/// Asks for every step that needs it, one after another. The answer is kept
/// with what the step does now, so it counts for nothing else.
async fn agree(mut plan: Plan, cx: &mut AsyncWindowContext) -> Result<Plan, SharedString> {
    let when = SharedString::from(plan.when.describe());
    for step in &mut plan.steps {
        let id = step.connection;
        let connections = cx
            .update(|_, cx| State::global(cx).connections.clone())
            .map_err(|_| "The window was closed.")?;
        let profile = connections.read_with(cx, |connections, _| connections.profile(id).cloned());
        let Some(profile) = profile else {
            let name = &step.connection_name;
            return Err(format!("The connection “{name}” was deleted.").into());
        };
        let is_protected = matches!(
            profile.environment,
            Environment::Production | Environment::Staging
        );
        if !is_protected || profile.params.read_only {
            step.agreed = None;
            continue;
        }
        let Some(question) = look(step, profile, connections, cx).await? else {
            continue;
        };
        let asked = cx.update(|_, cx| {
            guard::allows_always(
                question.connection,
                &question.counted,
                question.shown,
                when.clone(),
                cx,
            )
        });
        if !asked.map_err(|_| "The window was closed.")?.await {
            return Err("Nothing was saved, because you didn't agree.".into());
        }
        step.agreed = Some(question.mark);
    }
    Ok(plan)
}

/// `None` if there is nothing to ask, or if the user agreed to it before.
async fn look(
    step: &Step,
    profile: ConnectionProfile,
    connections: Entity<crate::state::connections::Connections>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Question>, SharedString> {
    let id = step.connection;
    let opened = connections.update(cx, |connections, cx| connections.open(id, cx));
    let opened = opened.recv().await;
    let connection = opened.map_err(|_| "The connection was closed.")?;
    let connection = connection.map_err(|error| {
        SharedString::from(format!(
            "“{}” is protected, so what this job does has to be looked at first. {}",
            step.connection_name, error.message
        ))
    })?;
    let asked = step.clone();
    let work = Running::start(move |control| {
        let job = asked.job_at(&ZonedDateTime::now());
        let work = Work::read(&asked, job, &profile, &connection, control)?;
        Ok(work.wants_consent(&asked).then_some(Question {
            connection: id,
            shown: work.sql,
            counted: work.counted,
            mark: work.mark,
        }))
    });
    work.result().await.map_err(|error| error.message.into())
}

impl Render for JobForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_new = self.is_new_job(cx);
        let steps: Vec<_> = (0..self.steps.len())
            .map(|ix| self.step_view(ix, cx).into_any_element())
            .collect();
        let is_empty = steps.is_empty();
        let left = v_flex()
            .children(
                self.into
                    .as_ref()
                    .map(|into| row("Add it to", into.field("Add it to"))),
            )
            .when(is_new, |left| {
                left.child(input("Name", &self.name))
                    .child(self.when_fields(cx))
                    .child(self.mail_fields(cx))
            })
            .when(!is_new, |left| {
                left.child(hint("It runs after the steps that are there.", cx))
            });
        let steps = v_flex()
            .id("steps")
            .flex_1()
            .min_h_0()
            .gap(size(10.))
            .overflow_y_scroll()
            .children(steps)
            .when(is_empty, |right| {
                right.child(ui::note(
                    NoteKind::Info,
                    "What should it do? Add SQL here. Backups, exports, and imports come from \
                     their own forms, with the button “Schedule…”.",
                    cx,
                ))
            })
            .when(is_new, |right| {
                right.child(
                    h_flex().flex_shrink_0().child(
                        ui::plain_button("add-sql", "Add SQL")
                            .icon(IconName::Plus)
                            .on_click(cx.listener(|this, _, window, cx| this.add_sql(window, cx))),
                    ),
                )
            })
            .when(is_new && self.steps.len() > 1, |right| {
                right.child(
                    ui::checkbox("go-on", "Go on with the next step if one fails")
                        .checked(self.go_on)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.go_on = *checked;
                            cx.notify();
                        })),
                )
            });
        let right = v_flex()
            .child(steps)
            .when(self.checking.is_some(), |right| {
                right.child(
                    h_flex()
                        .flex_shrink_0()
                        .min_h(size(22.))
                        .gap(size(8.))
                        .body()
                        .child(Spinner::new().small())
                        .child("Looking at what it does…"),
                )
            });
        parts::two_columns(390., left, right, self.error.clone(), window, cx)
    }
}
