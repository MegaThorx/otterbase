//! The dialog for filling a table with made-up rows.

use gpui_kit::{
    component::{
        Sizable as _, h_flex,
        input::{InputEvent, InputState},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::ObjectName,
    transfer::{ColumnPlan, Commit, Generate, Generator, Job, Spread},
};
use uuid::Uuid;

use super::{
    parts::{self, Shown},
    run,
};
use crate::{
    state::State,
    ui::{self, ActiveLook as _, Choice, Letters as _, NoteKind, size},
};

const PREVIEW_ROWS: u64 = 12;

/// How wide the columns of the list of columns are.
const COLUMN: f32 = 190.;
const KIND: f32 = 180.;
const NULLS: f32 = 72.;

/// The generators with their names, in the order they are offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Default,
    Null,
    Constant,
    OneOf,
    Pattern,
    Sequence,
    Number,
    Boolean,
    Date,
    DateTime,
    Time,
    Uuid,
    Words,
    Sentences,
    Json,
    FirstName,
    LastName,
    FullName,
    Email,
    Username,
    Phone,
    Street,
    City,
    Region,
    PostalCode,
    Country,
    CountryCode,
    Company,
    Job,
    Product,
    Color,
    Currency,
    Url,
    IpAddress,
    Reference,
}

const KINDS: [(Kind, &str); 35] = [
    (Kind::Default, "Left to the database"),
    (Kind::Null, "NULL"),
    (Kind::Constant, "Always the same"),
    (Kind::OneOf, "One of a list"),
    (Kind::Pattern, "Regular expression"),
    (Kind::Sequence, "Counting up"),
    (Kind::Number, "Number"),
    (Kind::Boolean, "Yes or no"),
    (Kind::Date, "Date"),
    (Kind::DateTime, "Date and time"),
    (Kind::Time, "Time"),
    (Kind::Uuid, "UUID"),
    (Kind::Words, "Words"),
    (Kind::Sentences, "Sentences"),
    (Kind::Json, "JSON"),
    (Kind::FirstName, "First name"),
    (Kind::LastName, "Last name"),
    (Kind::FullName, "Full name"),
    (Kind::Email, "Email address"),
    (Kind::Username, "User name"),
    (Kind::Phone, "Phone number"),
    (Kind::Street, "Street"),
    (Kind::City, "City"),
    (Kind::Region, "Region"),
    (Kind::PostalCode, "Postal code"),
    (Kind::Country, "Country"),
    (Kind::CountryCode, "Country code"),
    (Kind::Company, "Company"),
    (Kind::Job, "Job title"),
    (Kind::Product, "Product"),
    (Kind::Color, "Color"),
    (Kind::Currency, "Currency"),
    (Kind::Url, "Web address"),
    (Kind::IpAddress, "IP address"),
    (Kind::Reference, "From another table"),
];

const SPREADS: [(Spread, &str); 3] = [
    (Spread::Even, "Even"),
    (Spread::Middle, "Mostly medium"),
    (Spread::Low, "Mostly low"),
];

/// What a generator is, and what its fields say.
fn parts_of(generator: &Generator) -> (Kind, Vec<String>) {
    let range = |a: &dyn ToString, b: &dyn ToString| vec![a.to_string(), b.to_string()];
    match generator {
        Generator::Default => (Kind::Default, Vec::new()),
        Generator::Null => (Kind::Null, Vec::new()),
        Generator::Constant(value) => (Kind::Constant, vec![value.clone()]),
        Generator::OneOf(values) => (Kind::OneOf, vec![values.join(", ")]),
        Generator::Pattern(regex) => (Kind::Pattern, vec![regex.clone()]),
        Generator::Sequence { start, step } => (Kind::Sequence, range(start, step)),
        Generator::Number {
            min, max, decimals, ..
        } => {
            let mut fields = range(min, max);
            fields.push(decimals.to_string());
            (Kind::Number, fields)
        }
        Generator::Boolean { yes } => (Kind::Boolean, vec![yes.to_string()]),
        Generator::Date { from, to } => (Kind::Date, range(from, to)),
        Generator::DateTime { from, to } => (Kind::DateTime, range(from, to)),
        Generator::Words { min, max } => (Kind::Words, range(min, max)),
        Generator::Sentences { min, max } => (Kind::Sentences, range(min, max)),
        Generator::Reference { table, column } => {
            (Kind::Reference, vec![format!("{table}.{column}")])
        }
        Generator::Time => (Kind::Time, Vec::new()),
        Generator::Uuid => (Kind::Uuid, Vec::new()),
        Generator::Json => (Kind::Json, Vec::new()),
        Generator::FirstName => (Kind::FirstName, Vec::new()),
        Generator::LastName => (Kind::LastName, Vec::new()),
        Generator::FullName => (Kind::FullName, Vec::new()),
        Generator::Email => (Kind::Email, Vec::new()),
        Generator::Username => (Kind::Username, Vec::new()),
        Generator::Phone => (Kind::Phone, Vec::new()),
        Generator::Street => (Kind::Street, Vec::new()),
        Generator::City => (Kind::City, Vec::new()),
        Generator::Region => (Kind::Region, Vec::new()),
        Generator::PostalCode => (Kind::PostalCode, Vec::new()),
        Generator::Country => (Kind::Country, Vec::new()),
        Generator::CountryCode => (Kind::CountryCode, Vec::new()),
        Generator::Company => (Kind::Company, Vec::new()),
        Generator::Job => (Kind::Job, Vec::new()),
        Generator::Product => (Kind::Product, Vec::new()),
        Generator::Color => (Kind::Color, Vec::new()),
        Generator::Currency => (Kind::Currency, Vec::new()),
        Generator::Url => (Kind::Url, Vec::new()),
        Generator::IpAddress => (Kind::IpAddress, Vec::new()),
    }
}

/// The fields of a kind, with what they hold at first.
fn fields_of(kind: Kind) -> &'static [(&'static str, &'static str)] {
    match kind {
        Kind::Constant => &[("value", "")],
        Kind::OneOf => &[("values, separated by commas", "a, b, c")],
        Kind::Pattern => &[("regular expression", "[A-Z]{2}-[0-9]{4}")],
        Kind::Sequence => &[("from", "1"), ("step", "1")],
        Kind::Number => &[("from", "1"), ("to", "100"), ("decimals", "0")],
        Kind::Boolean => &[("percent yes", "50")],
        Kind::Date | Kind::DateTime => &[("from", "2025-01-01"), ("to", "2026-12-31")],
        Kind::Words => &[("from", "1"), ("to", "3")],
        Kind::Sentences => &[("from", "1"), ("to", "3")],
        Kind::Reference => &[("table.column", "")],
        _ => &[],
    }
}

fn generator(kind: Kind, fields: &[String], spread: Spread) -> Result<Generator, String> {
    fn read<T: std::str::FromStr>(fields: &[String], ix: usize) -> Result<T, String> {
        let text = fields.get(ix).map_or("", |field| field.trim());
        text.parse().map_err(|_| match text {
            "" => "a field is empty.".to_owned(),
            text => format!("“{text}” can't be used here."),
        })
    }
    let first = || fields.first().cloned().unwrap_or_default();
    Ok(match kind {
        Kind::Default => Generator::Default,
        Kind::Null => Generator::Null,
        Kind::Constant => Generator::Constant(first()),
        Kind::OneOf => {
            let values = first();
            let values = values.split(',').map(|value| value.trim().to_owned());
            Generator::OneOf(values.filter(|value| !value.is_empty()).collect())
        }
        Kind::Pattern => Generator::Pattern(first()),
        Kind::Sequence => Generator::Sequence {
            start: read(fields, 0)?,
            step: read(fields, 1)?,
        },
        Kind::Number => Generator::Number {
            min: read(fields, 0)?,
            max: read(fields, 1)?,
            decimals: read(fields, 2)?,
            spread,
        },
        Kind::Boolean => Generator::Boolean {
            yes: read(fields, 0)?,
        },
        Kind::Date => Generator::Date {
            from: read(fields, 0)?,
            to: read(fields, 1)?,
        },
        Kind::DateTime => Generator::DateTime {
            from: read(fields, 0)?,
            to: read(fields, 1)?,
        },
        Kind::Words => Generator::Words {
            min: read(fields, 0)?,
            max: read(fields, 1)?,
        },
        Kind::Sentences => Generator::Sentences {
            min: read(fields, 0)?,
            max: read(fields, 1)?,
        },
        Kind::Reference => {
            let text = first();
            let mut names = text.trim().rsplitn(3, '.');
            match (names.next(), names.next(), names.next()) {
                (Some(column), Some(table), Some(schema)) => Generator::Reference {
                    table: ObjectName::new(schema, table),
                    column: column.to_owned(),
                },
                _ => return Err("write the other column as schema.table.column.".into()),
            }
        }
        Kind::Time => Generator::Time,
        Kind::Uuid => Generator::Uuid,
        Kind::Json => Generator::Json,
        Kind::FirstName => Generator::FirstName,
        Kind::LastName => Generator::LastName,
        Kind::FullName => Generator::FullName,
        Kind::Email => Generator::Email,
        Kind::Username => Generator::Username,
        Kind::Phone => Generator::Phone,
        Kind::Street => Generator::Street,
        Kind::City => Generator::City,
        Kind::Region => Generator::Region,
        Kind::PostalCode => Generator::PostalCode,
        Kind::Country => Generator::Country,
        Kind::CountryCode => Generator::CountryCode,
        Kind::Company => Generator::Company,
        Kind::Job => Generator::Job,
        Kind::Product => Generator::Product,
        Kind::Color => Generator::Color,
        Kind::Currency => Generator::Currency,
        Kind::Url => Generator::Url,
        Kind::IpAddress => Generator::IpAddress,
    })
}

struct Line {
    column: String,
    type_name: SharedString,
    kind: Choice<Kind>,
    /// For which kind the fields are.
    current: Kind,
    fields: Vec<Entity<InputState>>,
    spread: Choice<Spread>,
    nulls: Entity<InputState>,
    nullable: bool,
    /// What was proposed, exactly.
    proposed: Generator,
}

struct GenerateForm {
    connection: Uuid,
    table: ObjectName,
    rows: Entity<InputState>,
    seed: Entity<InputState>,
    truncate: bool,
    lines: Vec<Line>,
    names: Vec<SharedString>,
    preview: Vec<Vec<Shown>>,
    /// Why there is no preview.
    trouble: Option<SharedString>,
    working: Option<Task<()>>,
    error: Option<SharedString>,
}

pub fn show(connection: Uuid, table: ObjectName, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| GenerateForm::new(connection, table, window, cx));
    open(form, window, cx);
}

fn open(form: Entity<GenerateForm>, window: &mut Window, cx: &mut App) {
    let about = form.read(cx).table.to_string();
    let start = form.read(cx).rows.clone();
    let (submitted, scheduled, counted) = (form.clone(), form.clone(), form.clone());
    let drawer = ui::Drawer::new("Test data", move |_, _| form.clone())
        .about(about)
        .width(960.)
        .stays()
        .left(move |_, _| {
            let form = scheduled.clone();
            run::schedule_button(move |cx| form.update(cx, GenerateForm::submit))
        })
        .buttons(move |_, cx| ui::drawer_buttons(counted.read(cx).wanted(cx)))
        .on_ok(move |_, cx| submitted.update(cx, GenerateForm::submit));
    ui::open_drawer(drawer, window, cx);
    start.update(cx, |rows, cx| {
        rows.focus(window, cx);
        rows.select_all(window, cx);
    });
    ui::hold_focus(window, cx);
}

impl GenerateForm {
    fn new(
        connection: Uuid,
        table: ObjectName,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            connection,
            table: table.clone(),
            rows: cx.new(|cx| InputState::new(window, cx).default_value("1000")),
            seed: cx.new(|cx| InputState::new(window, cx).default_value("1")),
            truncate: false,
            lines: Vec::new(),
            names: Vec::new(),
            preview: Vec::new(),
            trouble: None,
            working: None,
            error: None,
        };
        this.hear(&this.rows.clone(), cx);
        this.hear(&this.seed.clone(), cx);
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |c, cx| c.open(connection, cx));
        this.working = Some(cx.spawn_in(window, async move |this, cx| {
            let proposed = async {
                let closed = || SharedString::from("The connection was closed.");
                let connection = opened.recv().await.map_err(|_| closed())?;
                let connection = connection.map_err(|error| error.message)?;
                parts::background(move |control| {
                    Generate::propose(&connection, &table, 1000, control)
                })
                .await
            }
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.working = None;
                match proposed {
                    Ok((job, details)) => {
                        let lines = job.columns.into_iter().map(|plan| {
                            let column = details.relation.column(&plan.column);
                            let type_name = column.map_or("", |column| &column.type_name);
                            let nullable = column.is_none_or(|column| column.nullable);
                            Self::line(plan, type_name, nullable, window, cx)
                        });
                        this.lines = lines.collect();
                        this.show_rows(cx);
                    }
                    Err(error) => this.trouble = Some(error),
                }
                cx.notify();
            });
        }));
        this
    }

    fn hear(&self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        cx.subscribe(input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.show_rows(cx);
            }
        })
        .detach();
    }

    fn line(
        plan: ColumnPlan,
        type_name: &str,
        nullable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Line {
        let (current, values) = parts_of(&plan.generator);
        let kind = Choice::new(KINDS.map(|(v, t)| (v, t.into())), window, cx);
        kind.select(current, window, cx);
        let spread = Choice::new(SPREADS.map(|(v, t)| (v, t.into())), window, cx);
        if let Generator::Number { spread: how, .. } = &plan.generator {
            spread.select(*how, window, cx);
        }
        let nulls = cx.new(|cx| InputState::new(window, cx).default_value(plan.nulls.to_string()));
        cx.observe_in(kind.state(), window, |this, _, window, cx| {
            this.kinds_changed(window, cx)
        })
        .detach();
        cx.observe(&spread.state().clone(), |this, _, cx| this.show_rows(cx))
            .detach();
        cx.subscribe(&nulls, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.show_rows(cx);
            }
        })
        .detach();
        Line {
            column: plan.column,
            type_name: type_name.to_owned().into(),
            kind,
            current,
            fields: Self::make_fields(current, values, window, cx),
            spread,
            nulls,
            nullable,
            proposed: plan.generator,
        }
    }

    fn make_fields(
        kind: Kind,
        values: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Entity<InputState>> {
        let mut values = values.into_iter();
        let fields = fields_of(kind).iter().map(|(label, usual)| {
            let value = values.next().unwrap_or_else(|| (*usual).to_owned());
            let field = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(*label)
                    .default_value(value)
            });
            cx.subscribe(&field, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.show_rows(cx);
                }
            })
            .detach();
            field
        });
        fields.collect()
    }

    fn kinds_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;
        for ix in 0..self.lines.len() {
            let line = &self.lines[ix];
            let kind = line.kind.value(cx).unwrap_or(line.current);
            if kind != line.current {
                // Back to what was proposed, if it was that.
                let (proposed, values) = parts_of(&line.proposed);
                let values = if proposed == kind { values } else { Vec::new() };
                let fields = Self::make_fields(kind, values, window, cx);
                let line = &mut self.lines[ix];
                (line.current, line.fields) = (kind, fields);
                changed = true;
            }
        }
        if changed {
            self.show_rows(cx);
        }
    }

    fn job(&self, cx: &App) -> Result<Generate, SharedString> {
        let number = |input: &Entity<InputState>, what: &str| {
            let text = parts::text(input, cx).unwrap_or_default();
            let text = text.replace([',', ' '], "");
            text.parse::<u64>()
                .map_err(|_| SharedString::from(format!("Enter {what}.")))
        };
        let rows = number(&self.rows, "how many rows to add")?;
        let seed = number(&self.seed, "a whole number as the seed")?;
        let mut columns = Vec::new();
        for line in &self.lines {
            let fields: Vec<_> = line
                .fields
                .iter()
                .map(|f| f.read(cx).value().to_string())
                .collect();
            let is_same = parts_of(&line.proposed) == (line.current, fields.clone())
                && line.current != Kind::Number;
            let generator = match is_same {
                // Labels with commas would come apart in the field.
                true => line.proposed.clone(),
                false => {
                    let spread = line.spread.value(cx).unwrap_or_default();
                    generator(line.current, &fields, spread)
                        .map_err(|error| format!("{}: {error}", line.column))?
                }
            };
            let nulls = match line.nullable {
                false => 0,
                true => parts::text(&line.nulls, cx)
                    .map_or(Ok(0), |text| text.trim_end_matches('%').trim().parse())
                    .map_err(|_| format!("{}: NULL needs a share in percent.", line.column))?,
            };
            columns.push(ColumnPlan {
                column: line.column.clone(),
                generator,
                nulls,
            });
        }
        let job = Generate {
            table: self.table.clone(),
            rows,
            seed,
            columns,
            truncate: self.truncate,
            commit: Commit::AtEnd,
        };
        match job.problem() {
            Some(problem) => Err(problem.into()),
            None => Ok(job),
        }
    }

    fn show_rows(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
        if self.lines.is_empty() {
            return;
        }
        let job = match self.job(cx) {
            Ok(job) => job,
            Err(error) => {
                self.working = None;
                self.trouble = Some(error);
                return;
            }
        };
        let connections = State::global(cx).connections.read(cx);
        let Some(connection) = connections.connection(self.connection).cloned() else {
            return;
        };
        self.working = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(parts::PAUSE).await;
            let made =
                parts::background(move |control| job.preview(&connection, PREVIEW_ROWS, control))
                    .await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                match made {
                    Ok((names, rows)) => {
                        this.trouble = None;
                        this.names = names.into_iter().map(SharedString::from).collect();
                        let shown = |value: Option<String>| match value {
                            Some(value) => Shown::Value(value.into()),
                            None => Shown::Null,
                        };
                        let rows = rows.into_iter();
                        this.preview = rows
                            .map(|row| row.into_iter().map(shown).collect())
                            .collect();
                    }
                    Err(error) => this.trouble = Some(error),
                }
                cx.notify();
            });
        }));
    }

    /// Whether the dialog can close.
    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        if self.lines.is_empty() {
            return false;
        }
        match self.job(cx) {
            Ok(job) => {
                let title = format!("Test data for {}", self.table.name);
                let connection = self.connection;
                let again = run::again(cx, open, |form, problem, _, _| {
                    form.error = run::problem(problem);
                });
                cx.defer(move |cx| run::run(title, connection, Job::Generate(job), again, cx));
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let line = &self.lines[ix];
        let quiet = cx.look().quiet;
        let labels = fields_of(line.current);
        let has_short = labels.len() > 1 || line.current == Kind::Boolean;
        // Numbers have the most to fit into a line.
        let width = if labels.len() > 2 { 58. } else { 104. };
        let fields = line.fields.iter().zip(labels).map(|(field, (label, _))| {
            let input = ui::field(field, cx).aria_label(*label);
            match has_short {
                false => div().flex_1().min_w_0().child(input),
                true => h_flex()
                    .gap(size(6.))
                    .child(parts::note(*label, cx).flex_shrink_0())
                    .child(div().w(size(width)).child(input)),
            }
        });
        ui::list_row(("line", ix), false, cx)
            .min_h(size(40.))
            .child(
                h_flex()
                    .w(size(COLUMN))
                    .flex_shrink_0()
                    .gap(size(8.))
                    .child(
                        div()
                            .max_w(relative(0.75))
                            .flex_shrink_0()
                            .truncate()
                            .title_font()
                            .child(line.column.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .small_text()
                            .text_color(quiet)
                            .child(line.type_name.clone()),
                    ),
            )
            .child(
                div()
                    .w(size(KIND))
                    .flex_shrink_0()
                    .child(line.kind.field("Generator")),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(size(10.))
                    .children(fields)
                    .when(line.current == Kind::Number, |this| {
                        this.child(
                            div()
                                .flex_1()
                                .min_w(size(96.))
                                .child(line.spread.field("Distribution")),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w(size(NULLS))
                    .flex_shrink_0()
                    .gap(size(6.))
                    // Without it there is nothing to fill in.
                    .when(line.nullable, |this| {
                        this.child(
                            div()
                                .flex_1()
                                .child(ui::field(&line.nulls, cx).aria_label("Percent NULL")),
                        )
                        .child(parts::note("%", cx))
                    }),
            )
    }

    /// How many rows are asked for, as the button says.
    fn wanted(&self, cx: &App) -> SharedString {
        let rows = parts::text(&self.rows, cx).unwrap_or_default();
        match rows.replace([',', ' '], "").parse::<usize>() {
            Ok(rows) if rows > 0 => format!("Add {}", ui::count(rows, "row", "rows")).into(),
            _ => "Add rows".into(),
        }
    }
}

impl Render for GenerateForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let small = |label: &'static str, input: &Entity<InputState>, cx: &App| {
            h_flex().gap(size(10.)).body().child(label).child(
                div()
                    .w(size(100.))
                    .child(ui::field(input, cx).aria_label(label)),
            )
        };
        let top = h_flex()
            .flex_shrink_0()
            .gap(size(20.))
            .child(small("Rows", &self.rows, cx))
            .child(small("Seed", &self.seed, cx))
            .child(parts::note("The same seed makes the same rows.", cx))
            .child(ui::gap())
            .child(
                ui::checkbox("truncate", "Empty the table first")
                    .checked(self.truncate)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.truncate = *checked;
                        cx.notify();
                    })),
            );
        let rows: Vec<_> = (0..self.lines.len()).map(|ix| self.row(ix, cx)).collect();
        let head = ui::list_head(cx)
            .rounded_t(size(14.))
            .child(div().w(size(COLUMN)).flex_shrink_0().child("Column"))
            .child(div().w(size(KIND)).flex_shrink_0().child("Filled with"))
            .child(ui::gap())
            .child(div().w(size(NULLS)).flex_shrink_0().child("NULL"));
        let preview = match &self.trouble {
            Some(trouble) => ui::note(NoteKind::Danger, trouble.clone(), cx).into_any_element(),
            None => parts::rows_view("rows", &self.names, &self.preview, cx).into_any_element(),
        };
        v_flex()
            .h(parts::content_height(window))
            .gap(size(12.))
            .child(top)
            .child(
                parts::sheet(cx).min_h(size(120.)).child(head).child(
                    div()
                        .id("columns")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(rows),
                ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(size(20.))
                    .gap(size(8.))
                    .child(parts::heading("Preview"))
                    .when(self.working.is_some(), |this| {
                        this.child(Spinner::new().xsmall())
                    }),
            )
            .child(div().h(size(240.)).flex_shrink_0().child(preview))
            .children(
                self.error
                    .clone()
                    .map(|error| parts::problem(Some(error), cx).flex_shrink_0()),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, TestAppContext};
    use otterbase_core::{
        catalog::ObjectName,
        transfer::{Generator, Spread},
    };
    use otterbase_store::Store;

    use super::{GenerateForm, KINDS, Kind, fields_of, generator, parts_of};
    use crate::{
        features::transfer::run::{
            EntryState,
            testing::{finish, outcome, start, start_on},
        },
        tests::TestApp,
    };

    #[gpui_kit::test]
    fn a_table_is_filled(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let sql = "create table $schema.people (id int primary key, email text not null, age int)";
        let Some((id, schema)) = start(&mut app, sql) else {
            return;
        };
        let table = ObjectName::new(&schema, "people");
        let form = app.update(|window, cx| cx.new(|cx| GenerateForm::new(id, table, window, cx)));
        app.wait(|_, cx| !form.read(cx).preview.is_empty());
        app.update(|window, cx| {
            form.update(cx, |form, cx| {
                assert_eq!(form.lines[1].current, Kind::Email);
                form.lines[2].kind.select(Kind::OneOf, window, cx);
                form.kinds_changed(window, cx);
            });
        });
        // Not a number, which the server would refuse.
        app.update(|window, cx| {
            let field = form.read(cx).lines[2].fields[0].clone();
            super::parts::set(&field, "20, 30", window, cx);
            let job = form.read(cx).job(cx).unwrap();
            let expected = Generator::OneOf(vec!["20".into(), "30".into()]);
            assert_eq!(job.columns[2].generator, expected);
            assert!(form.update(cx, GenerateForm::submit));
        });
        let done = outcome(&mut app);
        assert!(
            matches!(&done, EntryState::Done(text) if text.contains("1,000 rows")),
            "{done:?}"
        );
        finish(&mut app, id, &schema);
    }

    #[gpui_kit::test]
    fn a_table_of_mysql_is_filled(cx: &mut TestAppContext) {
        a_table_is_filled_on("OTTERBASE_TEST_MYSQL_URL", cx);
    }

    #[gpui_kit::test]
    fn a_table_of_mariadb_is_filled(cx: &mut TestAppContext) {
        a_table_is_filled_on("OTTERBASE_TEST_MARIADB_URL", cx);
    }

    fn a_table_is_filled_on(server: &str, cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let sql = "create table $schema.people (id int auto_increment primary key, \
                   email varchar(60) not null unique, active boolean, tags set('a','b'))";
        let Some((id, schema)) = start_on(server, &mut app, sql) else {
            return;
        };
        let table = ObjectName::new(&schema, "people");
        let form = app.update(|window, cx| cx.new(|cx| GenerateForm::new(id, table, window, cx)));
        app.wait(|_, cx| !form.read(cx).preview.is_empty());
        app.update(|_, cx| {
            let kinds: Vec<_> = form.read(cx).lines.iter().map(|l| l.current).collect();
            assert_eq!(
                kinds,
                [Kind::Default, Kind::Email, Kind::Boolean, Kind::OneOf]
            );
            assert!(form.update(cx, GenerateForm::submit));
        });
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");
        finish(&mut app, id, &schema);
    }

    #[test]
    fn fields_say_what_the_generator_is() {
        for (kind, name) in KINDS {
            let usual = fields_of(kind).iter().map(|(label, value)| match *label {
                "table.column" => "public.other.id".to_owned(),
                _ => (*value).to_owned(),
            });
            let usual: Vec<_> = usual.collect();
            let made = generator(kind, &usual, Spread::Even).unwrap();
            assert_eq!(parts_of(&made), (kind, usual), "{name}");
        }
        let number = |from: &str| {
            let fields = [from, "9.5", "1"].map(str::to_owned);
            generator(super::Kind::Number, &fields, Spread::Low)
        };
        let expected = Generator::Number {
            min: 0.5,
            max: 9.5,
            decimals: 1,
            spread: Spread::Low,
        };
        assert_eq!(number("0.5"), Ok(expected));
        assert!(number("x").is_err());
    }
}
