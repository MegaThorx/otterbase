//! The dialog for reading a file into a table.

use std::path::PathBuf;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        list::ListState,
        spinner::Spinner,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    TypeCategory,
    catalog::{Generated, ObjectName},
    data::TableDetails,
    dialect::ValueKind,
    transfer::{
        Commit, Control, DateOrder, FileColumn, Import, ImportMode, Job, JobError, Mapping,
        NewColumn, NewTable, OnError, ValueOptions, Wanted, convert, guess, keep_json,
        match_columns,
        read::{Encoding, InputFormat, Sample, detect, row_elements, sample, sheets},
        tidy_name,
    },
};
use uuid::Uuid;

use super::{
    parts::{self, Names, PathEvent, PathField, Pick, Shown},
    run,
};
use crate::{
    registry::Setting,
    state::State,
    ui::{self, Choice},
};

/// So many rows are shown before the import.
const PREVIEW_ROWS: usize = 40;
/// And so many looked at to find out what the columns hold.
const LOOKED_AT: u64 = 10_000;

/// The folder a file was last taken from.
static FOLDER: Setting<Option<PathBuf>> = Setting::new("transfer.import_folder", None);

/// What was found in the file.
struct Found {
    format: InputFormat,
    sheets: Vec<String>,
    row_elements: Vec<String>,
    sample: Sample,
    columns: Vec<FileColumn>,
    values: ValueOptions,
}

/// One column of the file, and where it goes.
struct Line {
    from: String,
    example: SharedString,
    kind: ValueKind,
    goes: Goes,
}

enum Goes {
    /// Into one of the table.
    Known(Choice<Option<String>>),
    /// Into one that is created.
    New {
        wanted: bool,
        is_key: bool,
        name: Entity<InputState>,
        type_name: Entity<InputState>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Insert,
    Skip,
    Update,
}

struct ImportForm {
    connection: Uuid,
    /// For new tables.
    schema: String,
    file: Entity<PathField>,
    table: Entity<InputState>,
    tables: Vec<ObjectName>,
    table_names: Entity<ListState<Names>>,
    /// The table as the server knows it. `None` if it has to be created.
    details: Option<TableDetails>,
    /// The last one the server was asked about.
    looked_at: Option<ObjectName>,
    /// The name that was made from that of the file.
    proposed: Option<String>,
    found: Option<Found>,
    lines: Vec<Line>,
    controls: Option<Controls>,
    /// The user said what happens to objects in JSON.
    chose_nesting: bool,
    values: ValueOptions,
    mode: Choice<Mode>,
    key: Option<Choice<Vec<String>>>,
    truncate: bool,
    in_batches: bool,
    skip_errors: bool,
    rejects: Entity<PathField>,
    /// Rows as they would arrive.
    preview: Vec<Vec<Shown>>,
    names: Vec<SharedString>,
    reading: Option<Task<()>>,
    looking: Task<()>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

/// The fields for how the file is written. They are made anew with each file.
struct Controls {
    encoding: Choice<String>,
    delimiter: Choice<char>,
    quote: Choice<Option<char>>,
    null: Entity<InputState>,
    skip: Entity<InputState>,
    sheet: Option<Choice<String>>,
    row: Option<Choice<String>>,
    path: Entity<InputState>,
    decimal: Choice<(char, Option<char>)>,
    dates: Choice<DateOrder>,
    _subscriptions: Vec<Subscription>,
}

/// `table` is where the rows go, unless the user says otherwise.
pub fn show(
    connection: Uuid,
    schema: String,
    table: Option<ObjectName>,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| ImportForm::new(connection, &schema, table, window, cx));
    open(form, window, cx);
}

fn open(form: Entity<ImportForm>, window: &mut Window, cx: &mut App) {
    let start = form.read(cx).file.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let (submitted, scheduled) = (form.clone(), form.clone());
        dialog
            .title("Import")
            .w(px(1080.))
            .overlay_closable(false)
            .child(form.clone())
            .footer(run::footer("Import", move |cx| {
                scheduled.update(cx, ImportForm::submit)
            }))
            .on_ok(move |_, _, cx| submitted.update(cx, ImportForm::submit))
    });
    start.update(cx, |path, cx| {
        path.input().clone().update(cx, |i, cx| i.focus(window, cx))
    });
    ui::hold_focus(window, cx);
}

/// Everything about a file. `format` if the user chose it.
fn look_into(
    path: &std::path::Path,
    format: Option<InputFormat>,
    details: Option<&TableDetails>,
    chose_nesting: bool,
    control: &Control,
) -> Result<Found, JobError> {
    let mut format = match format {
        Some(format) => format,
        None => detect(path)?,
    };
    let sheets = match &format {
        InputFormat::Excel(_) => sheets(path)?,
        _ => Vec::new(),
    };
    let row_elements = match &format {
        InputFormat::Xml(_) => row_elements(path)?
            .into_iter()
            .map(|(path, _)| path)
            .collect(),
        _ => Vec::new(),
    };
    let mut rows = sample(path, &format, PREVIEW_ROWS)?;
    if !chose_nesting
        && let Some(details) = details
        && keep_json(&mut format, &rows.columns, details)
    {
        rows = sample(path, &format, PREVIEW_ROWS)?;
    }
    // The types of a new table have to fit every row.
    let limit = if details.is_some() {
        LOOKED_AT
    } else {
        u64::MAX
    };
    let guess = guess(path, &format, limit, control)?;
    Ok(Found {
        format,
        sheets,
        row_elements,
        sample: rows,
        columns: guess.columns,
        values: guess.values,
    })
}

fn category(kind: ValueKind) -> TypeCategory {
    use ValueKind::{
        BigInteger, Boolean, Date, DateTime, DateTimeZone, Decimal, Float, Integer, Json, Text,
        Time, Uuid,
    };
    match kind {
        Boolean => TypeCategory::Boolean,
        Integer | BigInteger | Decimal | Float => TypeCategory::Number,
        Date | Time | DateTime | DateTimeZone => TypeCategory::DateTime,
        Json => TypeCategory::Json,
        Uuid => TypeCategory::Other,
        Text => TypeCategory::Text,
    }
}

fn describe(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Boolean => "yes or no",
        ValueKind::Integer | ValueKind::BigInteger => "whole numbers",
        ValueKind::Decimal | ValueKind::Float => "numbers",
        ValueKind::Date => "dates",
        ValueKind::Time => "times",
        ValueKind::DateTime | ValueKind::DateTimeZone => "dates and times",
        ValueKind::Uuid => "UUIDs",
        ValueKind::Json => "JSON",
        ValueKind::Text => "text",
    }
}

impl ImportForm {
    fn new(
        connection: Uuid,
        schema: &str,
        table: Option<ObjectName>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let file =
            cx.new(|cx| PathField::new("File", Pick::Open, "CSV, Excel, JSON, or XML", window, cx));
        let rejects = cx.new(|cx| PathField::new("Rejects", Pick::Save, "Nowhere", window, cx));
        if let Some(folder) = FOLDER.get(cx) {
            let folder = format!("{}/", folder.display());
            let input = file.read(cx).input().clone();
            parts::set(&input, folder, window, cx);
        }
        let catalog = State::global(cx).catalogs.read(cx).catalog(connection);
        let tables = catalog.map_or(Vec::new(), |catalog| super::tables(&catalog));
        let start = match &table {
            Some(table) => table.to_string(),
            None => String::new(),
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(match schema {
                    "" => "database.new_table".to_owned(),
                    schema => format!("{schema}.new_table"),
                })
                .default_value(start)
        });
        let names = tables
            .iter()
            .map(|table| table.to_string().into())
            .collect();
        let modes = [
            (Mode::Insert, "Stop, and take all back"),
            (Mode::Skip, "Keep the row in the table"),
            (Mode::Update, "Change the row in the table"),
        ];
        let mode = Choice::new(modes.map(|(v, t)| (v, t.into())), window, cx);
        let subscriptions = vec![
            cx.subscribe_in(&file, window, |this, _, event, window, cx| {
                this.error = None;
                if matches!(event, PathEvent::Settled) {
                    this.read(None, window, cx);
                }
            }),
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.error = None;
                    this.look_at_table(window, cx);
                }
            }),
            cx.observe(mode.state(), |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            connection,
            schema: schema.to_owned(),
            chose_nesting: false,
            file,
            table_names: Names::of_list(&input, names, window, cx),
            table: input,
            tables,
            details: None,
            looked_at: None,
            proposed: None,
            found: None,
            lines: Vec::new(),
            controls: None,
            values: ValueOptions::default(),
            mode,
            key: None,
            truncate: false,
            in_batches: false,
            skip_errors: false,
            rejects,
            preview: Vec::new(),
            names: Vec::new(),
            reading: None,
            looking: Task::ready(()),
            error: None,
            _subscriptions: subscriptions,
        };
        this.look_at_table(window, cx);
        this
    }

    fn table_name(&self, cx: &App) -> Option<ObjectName> {
        let text = parts::text(&self.table, cx)?;
        // Names with points are found this way.
        let known = self.tables.iter().find(|table| table.to_string() == text);
        known.cloned().or_else(|| {
            Some(match text.split_once('.') {
                Some((schema, name)) => ObjectName::new(schema, name),
                None if self.schema.is_empty() => return None,
                None => ObjectName::new(&self.schema, &text),
            })
        })
    }

    /// Reads what the server knows about the table, once its name stands.
    fn look_at_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.table_name(cx) else {
            (self.details, self.looked_at) = (None, None);
            self.map(window, cx);
            return;
        };
        if self.looked_at.as_ref() == Some(&table) {
            return;
        }
        self.looked_at = Some(table.clone());
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |c, cx| c.open(self.connection, cx));
        self.looking = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(parts::PAUSE).await;
            let Ok(Ok(connection)) = opened.recv().await else {
                return;
            };
            let details = connection.describe_table(&table).recv().await;
            let _ = this.update_in(cx, |this, window, cx| {
                match details {
                    Ok(Ok(details)) => {
                        let is_same = details.is_none() && this.details.is_none();
                        this.details = details;
                        // Nothing depends on a table that isn't there.
                        if is_same {
                            return cx.notify();
                        }
                    }
                    Ok(Err(error)) => this.error = Some(error.message.into()),
                    Err(_) => return,
                }
                // Whether objects are kept depends on the table, and how much
                // is looked at.
                match this.found.is_some() {
                    true => this.read(this.format(cx), window, cx),
                    false => this.map(window, cx),
                }
            });
        });
    }

    /// Looks into the file, again if the user said how it is written.
    fn read(&mut self, format: Option<InputFormat>, window: &mut Window, cx: &mut Context<Self>) {
        self.reading = None;
        cx.notify();
        let is_new = format.is_none();
        let Some(path) = self.file.read(cx).path(cx) else {
            return;
        };
        if is_new {
            self.chose_nesting = false;
        }
        let (details, chose_nesting) = (self.details.clone(), self.chose_nesting);
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let found = parts::background(move |control| {
                // While it is still being typed.
                match path.is_file() {
                    true => {
                        look_into(&path, format, details.as_ref(), chose_nesting, control).map(Some)
                    }
                    false => Ok(None),
                }
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reading = None;
                match found {
                    Ok(Some(found)) => this.take(found, is_new, window, cx),
                    Ok(None) => this.forget(cx),
                    Err(error) => {
                        if is_new {
                            this.forget(cx);
                        }
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The dialog is opened once more. The file and the table can be different
    /// by now, but unless their columns are, all choices stay.
    fn look_again(&mut self, problem: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.error = run::problem(problem);
        let (Some(path), Some(table)) = (self.file.read(cx).path(cx), self.table_name(cx)) else {
            return;
        };
        let (format, chose_nesting) = (self.format(cx), self.chose_nesting);
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |c, cx| c.open(self.connection, cx));
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let looked = async {
                let closed = || SharedString::from("The connection was closed.");
                let connection = opened.recv().await.map_err(|_| closed())?;
                let connection = connection.map_err(|error| error.message)?;
                let details = connection.describe_table(&table).recv().await;
                let details = details.map_err(|_| closed())?;
                let details = details.map_err(|error| error.message)?;
                let known = details.clone();
                let found = parts::background(move |control| {
                    look_into(&path, format, known.as_ref(), chose_nesting, control)
                });
                Ok::<_, SharedString>((details, found.await?))
            }
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reading = None;
                cx.notify();
                let (details, found) = match looked {
                    Ok(looked) => looked,
                    Err(error) => return this.error = Some(error),
                };
                // Types that were guessed differ as soon as a wrong value is
                // corrected, which says nothing about the choices.
                let names = found.columns.iter().map(|column| &column.name);
                let is_same =
                    this.details == details && names.eq(this.lines.iter().map(|line| &line.from));
                if is_same {
                    for (line, column) in this.lines.iter_mut().zip(&found.columns) {
                        line.kind = column.kind;
                    }
                }
                (this.details, this.found) = (details, Some(found));
                match is_same {
                    true => this.show_rows(cx),
                    false => this.map(window, cx),
                }
            });
        }));
    }

    fn forget(&mut self, cx: &mut Context<Self>) {
        self.found = None;
        self.controls = None;
        self.lines.clear();
        self.preview.clear();
        cx.notify();
    }

    fn take(&mut self, found: Found, is_new: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        if is_new {
            self.values = found.values.clone();
            self.controls = Some(self.make_controls(&found, window, cx));
            let typed = parts::text(&self.table, cx);
            if (typed.is_none() || typed == self.proposed)
                && let Some(path) = self.file.read(cx).path(cx)
            {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let name = tidy_name(name.split('.').next().unwrap_or_default());
                let name = match self.schema.is_empty() {
                    true => name,
                    false => format!("{}.{name}", self.schema),
                };
                parts::set(&self.table, name.clone(), window, cx);
                self.proposed = Some(name);
            }
            if let Some(path) = self.file.read(cx).path(cx) {
                FOLDER.set(path.parent().map(ToOwned::to_owned), cx);
            }
        }
        self.found = Some(found);
        self.map(window, cx);
        if is_new {
            self.look_at_table(window, cx);
        }
    }

    fn make_controls(
        &self,
        found: &Found,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Controls {
        let (csv, excel) = match &found.format {
            InputFormat::Csv(csv) => (csv.clone(), Default::default()),
            InputFormat::Excel(excel) => (Default::default(), excel.clone()),
            _ => Default::default(),
        };
        let path = match &found.format {
            InputFormat::Json(json) => json.path.join("."),
            _ => String::new(),
        };
        let row = match &found.format {
            InputFormat::Xml(xml) => xml.row.clone(),
            _ => String::new(),
        };
        let text = |text: &str| (text.to_owned(), SharedString::from(text.to_owned()));
        let mut encodings: Vec<_> = Encoding::COMMON.map(text).to_vec();
        if !encodings.iter().any(|(name, _)| *name == csv.encoding.0) {
            encodings.push(text(&csv.encoding.0));
        }
        let encoding = Choice::new(encodings, window, cx);
        encoding.select(csv.encoding.0.clone(), window, cx);
        let mut delimiters: Vec<(char, SharedString)> = vec![
            (',', "Comma".into()),
            (';', "Semicolon".into()),
            ('\t', "Tab".into()),
            ('|', "Vertical line".into()),
        ];
        if !delimiters.iter().any(|(known, _)| *known == csv.delimiter) {
            delimiters.push((csv.delimiter, csv.delimiter.to_string().into()));
        }
        let delimiter = Choice::new(delimiters, window, cx);
        delimiter.select(csv.delimiter, window, cx);
        let quotes = [(Some('"'), "\""), (Some('\''), "'"), (None, "None")];
        let quote = Choice::new(quotes.map(|(v, t)| (v, t.into())), window, cx);
        quote.select(csv.quote, window, cx);
        let mut field = |value: String, placeholder: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let null = field(csv.nulls.join(", "), "Nothing between the separators");
        let skip = field(
            match csv.skip_lines + u64::from(excel.skip_rows) {
                0 => String::new(),
                lines => lines.to_string(),
            },
            "0",
        );
        let path = field(path, "The whole file");
        let sheet = (!found.sheets.is_empty()).then(|| {
            let choice = Choice::new(found.sheets.iter().map(|name| text(name)), window, cx);
            if let Some(sheet) = excel.sheet {
                choice.select(sheet, window, cx);
            }
            choice
        });
        let row = (!found.row_elements.is_empty()).then(|| {
            let elements = found.row_elements.iter();
            let choice = Choice::new(elements.map(|name| text(name)), window, cx);
            choice.select(row, window, cx);
            choice
        });
        let numbers = [
            (('.', None), "1234.56"),
            (('.', Some(',')), "1,234.56"),
            ((',', None), "1234,56"),
            ((',', Some('.')), "1.234,56"),
            ((',', Some(' ')), "1 234,56"),
            (('.', Some('\'')), "1'234.56"),
        ];
        let decimal = Choice::new(numbers.map(|(v, t)| (v, t.into())), window, cx);
        decimal.select((found.values.decimal, found.values.thousands), window, cx);
        let dates = [
            (DateOrder::DayMonthYear, "Day first, 24.12.2026"),
            (DateOrder::MonthDayYear, "Month first, 12/24/2026"),
        ];
        let dates = Choice::new(dates.map(|(v, t)| (v, t.into())), window, cx);
        dates.select(found.values.dates, window, cx);

        let mut subscriptions = Vec::new();
        macro_rules! reads_again {
            ($($choice:expr),*) => {
                $(subscriptions.push(cx.observe_in(
                    $choice.state(), window, |this, _, window, cx| this.format_changed(window, cx),
                ));)*
            };
        }
        reads_again!(encoding, delimiter, quote);
        if let Some(sheet) = &sheet {
            reads_again!(sheet);
        }
        if let Some(row) = &row {
            reads_again!(row);
        }
        for input in [&null, &skip, &path] {
            subscriptions.push(
                cx.subscribe_in(input, window, |this, _, event, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.format_changed(window, cx);
                    }
                }),
            );
        }
        let state = decimal.state().clone();
        subscriptions.push(cx.observe(&state, |this, _, cx| this.values_changed(cx)));
        let state = dates.state().clone();
        subscriptions.push(cx.observe(&state, |this, _, cx| this.values_changed(cx)));
        Controls {
            encoding,
            delimiter,
            quote,
            null,
            skip,
            sheet,
            row,
            path,
            decimal,
            dates,
            _subscriptions: subscriptions,
        }
    }

    /// The format as the fields say.
    fn format(&self, cx: &App) -> Option<InputFormat> {
        let mut format = self.found.as_ref()?.format.clone();
        let controls = self.controls.as_ref()?;
        let skip = parts::text(&controls.skip, cx).and_then(|lines| lines.parse().ok());
        match &mut format {
            InputFormat::Csv(csv) => {
                csv.encoding = Encoding(controls.encoding.value(cx)?);
                csv.delimiter = controls.delimiter.value(cx)?;
                csv.quote = controls.quote.value(cx)?;
                csv.skip_lines = skip.unwrap_or(0);
                let nulls = controls.null.read(cx).value();
                csv.nulls = nulls
                    .split(',')
                    .map(|null| null.trim().to_owned())
                    .collect();
            }
            InputFormat::Excel(excel) => {
                excel.sheet = controls.sheet.as_ref().and_then(|sheet| sheet.value(cx));
                excel.skip_rows = skip.unwrap_or(0) as u32;
            }
            InputFormat::Json(json) => {
                let path = parts::text(&controls.path, cx).unwrap_or_default();
                let names = path.split('.').filter(|name| !name.is_empty());
                json.path = names.map(str::to_owned).collect();
            }
            InputFormat::Xml(xml) => {
                if let Some(row) = controls.row.as_ref().and_then(|row| row.value(cx)) {
                    xml.row = row;
                }
            }
        }
        Some(format)
    }

    fn format_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(format) = self.format(cx) else {
            return;
        };
        let is_same = self
            .found
            .as_ref()
            .is_some_and(|found| found.format == format);
        if !is_same {
            self.change_format(format, window, cx);
        }
    }

    fn change_format(&mut self, format: InputFormat, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(found) = &mut self.found {
            found.format = format.clone();
        }
        self.read(Some(format), window, cx);
    }

    fn values_changed(&mut self, cx: &mut Context<Self>) {
        let Some(controls) = &self.controls else {
            return;
        };
        if let Some((decimal, thousands)) = controls.decimal.value(cx) {
            (self.values.decimal, self.values.thousands) = (decimal, thousands);
        }
        if let Some(dates) = controls.dates.value(cx) {
            self.values.dates = dates;
        }
        self.show_rows(cx);
    }

    /// Proposes where each column goes.
    fn map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lines.clear();
        self.key = None;
        let Some(found) = &self.found else {
            return cx.notify();
        };
        let dialect = ui::dialect(self.connection, cx);
        let names: Vec<_> = found
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect();
        let targets = self.details.as_ref().map(|details| {
            let columns = details.relation.columns.iter();
            let writable = columns.filter(|column| {
                !matches!(
                    column.generated,
                    Generated::Stored(_) | Generated::Virtual(_)
                )
            });
            let known: Vec<_> = writable
                .map(|column| (column.name.clone(), column.type_name.clone()))
                .collect();
            let columns: Vec<_> = known.iter().map(|(name, _)| name.clone()).collect();
            (match_columns(&names, &columns), known)
        });
        let mut lines = Vec::new();
        for (ix, column) in found.columns.iter().enumerate() {
            let mut examples = found.sample.rows.iter().map(|row| row.get(ix).0);
            let example = examples
                .find(|text| !text.trim().is_empty())
                .unwrap_or_default();
            let example: String = example.chars().take(60).collect();
            let goes = match &targets {
                Some((matched, known)) => {
                    let mut options = vec![(None, SharedString::from("Leave out"))];
                    options.extend(known.iter().map(|(name, type_name)| {
                        (Some(name.clone()), format!("{name}  ({type_name})").into())
                    }));
                    let choice = Choice::new(options, window, cx);
                    choice.select(matched[ix].clone(), window, cx);
                    cx.observe(choice.state(), |this, _, cx| this.show_rows(cx))
                        .detach();
                    Goes::Known(choice)
                }
                None => {
                    let mut field = |text: String| {
                        let field = cx.new(|cx| InputState::new(window, cx).default_value(text));
                        cx.subscribe(&field, |this: &mut Self, _, event, cx| {
                            if matches!(event, InputEvent::Change) {
                                this.show_rows(cx);
                            }
                        })
                        .detach();
                        field
                    };
                    let type_name = dialect.map_or("text", |d| d.type_for(column.kind));
                    let is_id = ix == 0
                        && column.name.eq_ignore_ascii_case("id")
                        && !column.has_nulls
                        && matches!(column.kind, ValueKind::Integer | ValueKind::BigInteger);
                    Goes::New {
                        wanted: true,
                        is_key: is_id,
                        name: field(tidy_name(&column.name)),
                        type_name: field(type_name.to_owned()),
                    }
                }
            };
            lines.push(Line {
                from: column.name.clone(),
                example: example.lines().next().unwrap_or_default().to_owned().into(),
                kind: column.kind,
                goes,
            });
        }
        self.lines = lines;
        let keys = self.details.as_ref().map(|details| details.keys.clone());
        if let Some(keys) = keys.filter(|keys| !keys.is_empty()) {
            let options = keys.into_iter().map(|key| {
                let title = key.join(", ").into();
                (key, title)
            });
            self.key = Some(Choice::new(options, window, cx));
        }
        self.show_rows(cx);
    }

    fn set_key(&mut self, ix: usize, is: bool, window: &mut Window, cx: &mut Context<Self>) {
        let dialect = ui::dialect(self.connection, cx);
        let line = &mut self.lines[ix];
        if let Goes::New {
            is_key, type_name, ..
        } = &mut line.goes
        {
            *is_key = is;
            // Not every type can be in a key. What the user wrote stays.
            if let Some(dialect) = dialect {
                let (usual, key) = (dialect.type_for(line.kind), dialect.key_type_for(line.kind));
                let (before, after) = if is { (usual, key) } else { (key, usual) };
                if before != after && parts::text(type_name, cx).as_deref() == Some(before) {
                    parts::set(&type_name.clone(), after, window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Where a column goes, with its type. `None` if it is left out.
    fn target(&self, line: &Line, cx: &App) -> Option<(String, Wanted)> {
        let from_json = self
            .found
            .as_ref()
            .is_some_and(|found| matches!(found.format, InputFormat::Json(_)));
        let dynamic = ui::dialect(self.connection, cx).is_some_and(|d| d.has_dynamic_types());
        match &line.goes {
            Goes::Known(choice) => {
                let name = choice.value(cx).flatten()?;
                let column = self.details.as_ref()?.relation.column(&name)?;
                let wanted = Wanted {
                    type_name: column.type_name.clone(),
                    category: column.category,
                    from_json,
                    dynamic,
                };
                Some((name, wanted))
            }
            Goes::New {
                wanted,
                name,
                type_name,
                ..
            } => {
                let written = parts::text(type_name, cx).unwrap_or_default();
                // The server knows best what another type takes.
                let dialect = ui::dialect(self.connection, cx);
                let is_guess = dialect.is_some_and(|d| {
                    [d.type_for(line.kind), d.key_type_for(line.kind)].contains(&&*written)
                });
                let kind = if is_guess { line.kind } else { ValueKind::Text };
                let type_name = Wanted {
                    type_name: written,
                    category: category(kind),
                    from_json,
                    dynamic,
                };
                wanted
                    .then(|| Some((parts::text(name, cx)?, type_name)))
                    .flatten()
            }
        }
    }

    fn show_rows(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(found) = &self.found else {
            self.preview.clear();
            return;
        };
        let targets: Vec<_> = self
            .lines
            .iter()
            .enumerate()
            .filter_map(|(ix, line)| Some((ix, self.target(line, cx)?)))
            .collect();
        self.names = targets
            .iter()
            .map(|(_, (name, _))| name.clone().into())
            .collect();
        let rows = found.sample.rows.iter().map(|row| {
            let cells = targets.iter().map(|(ix, (_, wanted))| {
                let (text, kind) = row.get(*ix);
                match convert(text, kind, wanted, &self.values) {
                    Ok(Some(value)) => Shown::Value(value.into_owned().into()),
                    Ok(None) => Shown::Null,
                    Err(problem) => Shown::Wrong(format!("“{text}” {problem}").into()),
                }
            });
            cells.collect()
        });
        self.preview = rows.collect();
    }

    fn job(&self, cx: &App) -> Result<Import, SharedString> {
        let file = self.file.read(cx).path(cx).ok_or("Choose a file.")?;
        let Some(format) = self.format(cx) else {
            return Err("Choose a file that can be read.".into());
        };
        let table = self.table_name(cx).ok_or_else(|| {
            match self.schema.is_empty() && parts::text(&self.table, cx).is_some() {
                true => "Write the table as database.table.",
                false => "Enter the name of a table.",
            }
        })?;
        let mut columns = Vec::new();
        let mut new = NewTable::default();
        for line in &self.lines {
            let Some((to, wanted)) = self.target(line, cx) else {
                continue;
            };
            if let Goes::New { is_key, .. } = &line.goes {
                if *is_key {
                    new.primary_key.push(to.clone());
                }
                new.columns.push(NewColumn {
                    name: to.clone(),
                    type_name: wanted.type_name,
                });
            }
            columns.push(Mapping {
                from: line.from.clone(),
                to,
            });
        }
        let mode = match self.mode.value(cx).unwrap_or(Mode::Insert) {
            _ if self.details.is_none() => ImportMode::Insert,
            Mode::Insert => ImportMode::Insert,
            Mode::Skip => ImportMode::Skip,
            Mode::Update => ImportMode::Update {
                key: self
                    .key
                    .as_ref()
                    .and_then(|key| key.value(cx))
                    .unwrap_or_default(),
            },
        };
        let job = Import {
            file,
            format,
            values: self.values.clone(),
            table,
            create: self.details.is_none().then_some(new),
            columns,
            mode,
            truncate: self.truncate && self.details.is_some(),
            commit: match self.in_batches {
                true => Commit::EachBatch,
                false => Commit::AtEnd,
            },
            on_error: match self.skip_errors {
                true => OnError::Skip {
                    limit: None,
                    rejects: self.rejects.read(cx).path(cx),
                },
                false => OnError::Stop,
            },
        };
        let dialect = ui::dialect(self.connection, cx).ok_or("The connection is gone.")?;
        match job.problem(dialect) {
            Some(problem) => Err(problem.into()),
            None => Ok(job),
        }
    }

    /// Whether the dialog can close.
    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        if self.reading.is_some() {
            self.error = Some("The file is still being looked at.".into());
            return false;
        }
        match self.job(cx) {
            Ok(job) => {
                let title = format!("Import into {}", job.table.name);
                let connection = self.connection;
                let again = run::again(cx, open, Self::look_again);
                cx.defer(move |cx| run::run(title, connection, Job::Import(job), again, cx));
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    fn file_options(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (found, controls) = (self.found.as_ref()?, self.controls.as_ref()?);
        let header = |checked: bool, cx: &mut Context<Self>| {
            parts::indented(
                ui::checkbox("header", "Names of the columns first")
                    .checked(checked)
                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                        let Some(mut format) = this.format(cx) else {
                            return;
                        };
                        match &mut format {
                            InputFormat::Csv(csv) => csv.header = *checked,
                            InputFormat::Excel(excel) => excel.header = *checked,
                            _ => {}
                        }
                        this.change_format(format, window, cx);
                    })),
            )
        };
        let page = v_flex()
            .gap_1p5()
            .child(parts::heading(format!("{} file", found.format.name())));
        let page = match &found.format {
            InputFormat::Csv(csv) => page
                .child(parts::row(
                    "Encoding",
                    controls.encoding.field("Encoding").small(),
                ))
                .child(parts::row(
                    "Separator",
                    controls.delimiter.field("Separator").small(),
                ))
                .child(parts::row("Quotes", controls.quote.field("Quotes").small()))
                .child(parts::input("NULL is", &controls.null))
                .child(parts::input("Lines to skip", &controls.skip))
                .child(header(csv.header, cx)),
            InputFormat::Excel(excel) => page
                .children(
                    controls
                        .sheet
                        .as_ref()
                        .map(|sheet| parts::row("Sheet", sheet.field("Sheet").small())),
                )
                .child(parts::input("Rows to skip", &controls.skip))
                .child(header(excel.header, cx)),
            InputFormat::Json(json) => page
                .child(parts::input("Rows are in", &controls.path))
                .child(parts::indented(
                    ui::checkbox("flatten", "Nested fields as columns")
                        .checked(json.flatten)
                        .on_click(cx.listener(|this, checked: &bool, window, cx| {
                            let Some(mut format) = this.format(cx) else {
                                return;
                            };
                            if let InputFormat::Json(json) = &mut format {
                                json.flatten = *checked;
                            }
                            this.chose_nesting = true;
                            this.change_format(format, window, cx);
                        })),
                )),
            InputFormat::Xml(_) => page.children(
                controls
                    .row
                    .as_ref()
                    .map(|row| parts::row("Row element", row.field("Row element").small())),
            ),
        };
        Some(
            page.child(parts::row(
                "Numbers",
                controls.decimal.field("Numbers").small(),
            ))
            .child(parts::row("Dates", controls.dates.field("Dates").small()))
            .child(parts::indented(
                ui::checkbox("empty", "Empty text is NULL")
                    .checked(self.values.empty_is_null)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.values.empty_is_null = *checked;
                        this.show_rows(cx);
                    })),
            )),
        )
    }

    fn table_options(&self, cx: &mut Context<Self>) -> Div {
        let mode = self.mode.value(cx).unwrap_or(Mode::Insert);
        let is_known = self.details.is_some();
        v_flex()
            .gap_1p5()
            .child(parts::heading("Rows"))
            .when(is_known, |page| {
                page.child(parts::row(
                    "If it exists",
                    self.mode.field("If it exists").small(),
                ))
                .when(mode == Mode::Update, |page| match &self.key {
                    Some(key) => page.child(parts::row("Found by", key.field("Found by").small())),
                    None => page.child(parts::hint(
                        "This table has no key by which rows could be found.",
                        cx,
                    )),
                })
                .child(parts::indented(
                    ui::checkbox("truncate", "Empty the table first")
                        .checked(self.truncate)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.truncate = *checked;
                            cx.notify();
                        })),
                ))
            })
            .child(parts::indented(
                ui::checkbox("skip-errors", "Leave out rows that don't fit")
                    .checked(self.skip_errors)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.skip_errors = *checked;
                        cx.notify();
                    })),
            ))
            .when(self.skip_errors, |page| {
                page.child(parts::row("Write them to", self.rejects.clone()))
            })
            .child(parts::indented(
                ui::checkbox("batches", "Keep each part once it is there")
                    .checked(self.in_batches)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.in_batches = *checked;
                        cx.notify();
                    })),
            ))
    }

    fn line(&self, ix: usize, cx: &mut Context<Self>) -> Div {
        let line = &self.lines[ix];
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let is_new = matches!(line.goes, Goes::New { .. });
        let from = h_flex()
            // A new column has more to fill in.
            .w(px(if is_new { 210. } else { 280. }))
            .flex_shrink_0()
            .gap_2()
            .child(
                div()
                    .id(("from", ix))
                    .w(px(if is_new { 110. } else { 130. }))
                    .flex_shrink_0()
                    .text_sm()
                    .truncate()
                    .tooltip({
                        let text = format!("{}: {}", line.from, describe(line.kind));
                        move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                    })
                    .child(line.from.clone()),
            )
            .child(
                div()
                    .min_w_0()
                    .text_xs()
                    .truncate()
                    .text_color(muted)
                    .child(line.example.clone()),
            );
        let to = match &line.goes {
            Goes::Known(choice) => div()
                .flex_1()
                .min_w_0()
                .child(choice.field("Column").small()),
            Goes::New {
                wanted,
                is_key,
                name,
                type_name,
            } => h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(
                    Checkbox::new(("wanted", ix))
                        .accessibility_label("Import this column")
                        .checked(*wanted)
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            if let Goes::New { wanted, .. } = &mut this.lines[ix].goes {
                                *wanted = *checked;
                            }
                            this.show_rows(cx);
                        })),
                )
                .child(
                    div().flex_1().child(
                        Input::new(name)
                            .small()
                            .disabled(!wanted)
                            .aria_label("Name"),
                    ),
                )
                .child(
                    div().w(px(120.)).child(
                        Input::new(type_name)
                            .small()
                            .disabled(!wanted)
                            .aria_label("Type"),
                    ),
                )
                .child(
                    Checkbox::new(("key", ix))
                        .label("Key")
                        .checked(*is_key)
                        .disabled(!wanted)
                        .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                            this.set_key(ix, *checked, window, cx);
                        })),
                ),
        };
        h_flex()
            .px_2()
            .py_1()
            .gap_3()
            .border_b_1()
            .border_color(border)
            .child(from)
            .child(Icon::new(IconName::ArrowRight).xsmall().text_color(muted))
            .child(to)
    }
}

impl Render for ImportForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, radius) = (theme.border, theme.radius);
        let table = match (&self.details, self.table_name(cx)) {
            (_, None) => None,
            (Some(details), _) => Some(match details.relation.estimated_rows {
                Some(rows) => format!("Has about {}.", ui::count(rows as usize, "row", "rows")),
                None => "This table is there already.".into(),
            }),
            (None, Some(_)) => Some("This table will be created.".into()),
        };
        let left = v_flex()
            .id("options")
            .w(px(390.))
            .flex_shrink_0()
            .gap_3()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .gap_1p5()
                    .child(parts::row("File", self.file.clone()))
                    .child(parts::row(
                        "Table",
                        Input::new(&self.table)
                            .small()
                            .aria_label("Table")
                            .list(&self.table_names),
                    ))
                    .children(table.map(|text| parts::hint(text, cx))),
            )
            .children(self.file_options(cx))
            .when(self.found.is_some(), |left| {
                left.child(self.table_options(cx))
            });
        let right = match &self.found {
            None => div().flex_1().child(parts::empty(
                "Choose a file. How it is written is found out by looking at it.",
                self.reading.is_some(),
                cx,
            )),
            Some(found) => {
                let lines: Vec<_> = (0..self.lines.len()).map(|ix| self.line(ix, cx)).collect();
                let bad = found.sample.bad.first().map(|(line, reason)| {
                    parts::note(format!("Line {line} can't be read: {reason}"), cx)
                });
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .h(px(20.))
                            .gap_2()
                            .child(parts::heading("Columns"))
                            .when(self.reading.is_some(), |this| {
                                this.child(Spinner::new().xsmall())
                            }),
                    )
                    .child(
                        div()
                            .id("columns")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .rounded(radius)
                            .border_1()
                            .border_color(border)
                            .children(lines),
                    )
                    .child(parts::heading("Preview"))
                    .children(bad)
                    .child(div().h(px(190.)).flex_shrink_0().child(parts::rows_view(
                        "rows",
                        &self.names,
                        &self.preview,
                        cx,
                    )))
            }
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .h(parts::content_height(window))
                    .items_stretch()
                    .gap_5()
                    .child(left)
                    .child(right),
            )
            .child(parts::problem(self.error.clone(), cx))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{
        App, AppContext as _, Entity, TestAppContext, Window, component::WindowExt as _,
    };
    use otterbase_core::catalog::ObjectName;
    use otterbase_store::Store;
    use uuid::Uuid;

    use super::{Goes, ImportForm, Mode, parts, run};
    use crate::{
        features::{
            table_data,
            transfer::run::{
                EntryState,
                testing::{execute, finish, outcome, start, start_on},
            },
        },
        tests::TestApp,
    };

    fn open(app: &mut TestApp, id: Uuid, schema: &str, table: Option<&str>) -> Entity<ImportForm> {
        let table = table.map(|table| ObjectName::new(schema, table));
        app.update(|window, cx| cx.new(|cx| ImportForm::new(id, schema, table, window, cx)))
    }

    #[track_caller]
    fn choose(app: &mut TestApp, form: &Entity<ImportForm>, path: &std::path::Path) {
        app.update(|window, cx| {
            let input = form.read(cx).file.read(cx).input().clone();
            input.update(cx, |input, cx| {
                input.replace_all(path.display().to_string(), window, cx);
            });
        });
        app.wait(|_, cx| {
            let form = form.read(cx);
            form.found.is_some() && form.reading.is_none()
        });
    }

    #[gpui_kit::test]
    fn a_file_becomes_a_table_and_changes_it(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let Some((id, schema)) = start(&mut app, "") else {
            return;
        };
        let path = folder.path().join("Kunden 2026.csv");
        std::fs::write(&path, "ID;Name;Betrag\n1;Zoë;1.234,50\n2;Ann;7,25\n").unwrap();
        let form = open(&mut app, id, &schema, None);
        choose(&mut app, &form, &path);
        app.update(|_, cx| {
            let form = form.read(cx);
            let job = form.job(cx).unwrap();
            assert_eq!(job.table, ObjectName::new(&schema, "kunden_2026"));
            let new = job.create.unwrap();
            let types: Vec<_> = new.columns.iter().map(|c| c.type_name.as_str()).collect();
            assert_eq!(types, ["integer", "text", "numeric"]);
            assert_eq!(new.primary_key, ["id"]);
            assert_eq!(form.preview[0][2], parts::Shown::Value("1234.50".into()));
        });
        assert!(app.update(|_, cx| form.update(cx, ImportForm::submit)));
        let done = outcome(&mut app);
        assert!(
            matches!(&done, EntryState::Done(text) if text.contains('2')),
            "{done:?}"
        );

        // Now it is there, with a key to find rows by.
        let name = ObjectName::new(&schema, "kunden_2026");
        let tab =
            app.update(|window, cx| table_data::open(id, name, Default::default(), window, cx));
        let results = app.update(|_, cx| tab.read(cx).results.clone());
        let has = |count: usize| {
            let results = results.clone();
            move |_: &mut Window, cx: &mut App| results.read(cx).grid.read(cx).loaded(cx) == count
        };
        app.wait(has(2));
        std::fs::write(&path, "ID;Name;Betrag\n2;Anna;8,00\n3;Bo;x\n4;Cy;1\n").unwrap();
        let form = open(&mut app, id, &schema, Some("kunden_2026"));
        app.wait(|_, cx| form.read(cx).details.is_some());
        choose(&mut app, &form, &path);
        app.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.mode.select(Mode::Update, window, cx);
                form.skip_errors = true;
                let wrong = &form.preview[1][2];
                assert!(matches!(wrong, parts::Shown::Wrong(_)), "{wrong:?}");
                assert!(form.submit(cx));
            });
        });
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Partial(_)), "{done:?}");
        // The open tab shows it.
        app.wait(has(3));
        finish(&mut app, id, &schema);
    }

    #[gpui_kit::test]
    fn a_failed_import_can_be_tried_again(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let sql = "create table $schema.t (id int primary key, name text, note text)";
        let Some((id, schema)) = start(&mut app, sql) else {
            return;
        };
        let path = folder.path().join("t.csv");
        std::fs::write(&path, "id,name,note\n1,a,x\nzwei,b,y\n").unwrap();
        let form = open(&mut app, id, &schema, Some("t"));
        app.wait(|_, cx| form.read(cx).details.is_some());
        choose(&mut app, &form, &path);
        app.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.mode.select(Mode::Skip, window, cx);
                let Goes::Known(note) = &form.lines[2].goes else {
                    panic!("the table is there");
                };
                note.select(None, window, cx);
                assert!(form.submit(cx));
            });
        });
        let failed = outcome(&mut app);
        assert!(matches!(failed, EntryState::Failed(_)), "{failed:?}");

        // Everything is as it was, and says what went wrong, although the
        // corrected file has a number where it had text.
        std::fs::write(&path, "id,name,note\n1,a,x\n2,b,y\n").unwrap();
        app.pass(Duration::from_millis(500));
        // As the panel does it, which has to take the notice along.
        let log = app.update(|_, cx| run::log(cx));
        let again = app.update(|_, cx| log.read(cx).entries[0].again().unwrap());
        assert_eq!(app.update(|window, cx| window.notifications(cx).len()), 1);
        app.update(|window, cx| again(window, cx));
        app.wait(|window, cx| window.notifications(cx).is_empty());
        app.wait(|window, cx| window.has_active_dialog(cx) && form.read(cx).reading.is_none());
        app.update(|_, cx| {
            form.update(cx, |form, cx| {
                assert!(form.error.as_ref().unwrap().contains("zwei"));
                let job = form.job(cx).unwrap();
                assert_eq!(form.mode.value(cx), Some(Mode::Skip));
                assert_eq!(job.columns.len(), 2);
                assert!(form.submit(cx));
            });
        });
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");
        let left = app.update(|_, cx| log.read(cx).entries[1].again().is_some());
        assert!(!left, "nothing is wrong any more");

        // Another table needs other choices.
        execute(
            &mut app,
            id,
            &format!("alter table {schema}.t drop column note"),
        );
        app.update(|window, cx| {
            form.update(cx, |form, cx| form.look_again("".into(), window, cx));
        });
        app.wait(|_, cx| form.read(cx).reading.is_none());
        let lines = app.update(|_, cx| form.read(cx).job(cx).unwrap().columns.len());
        assert_eq!(lines, 2);
        finish(&mut app, id, &schema);
    }

    #[gpui_kit::test]
    fn files_go_into_mysql(cx: &mut TestAppContext) {
        files_go_into("OTTERBASE_TEST_MYSQL_URL", cx);
    }

    #[gpui_kit::test]
    fn files_go_into_mariadb(cx: &mut TestAppContext) {
        files_go_into("OTTERBASE_TEST_MARIADB_URL", cx);
    }

    fn files_go_into(server: &str, cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let Some((id, schema)) = start_on(server, &mut app, "") else {
            return;
        };
        let path = folder.path().join("stock.csv");
        std::fs::write(
            &path,
            "Sku;Since;Active;Price\na;24.12.2025;yes;1,5\nb;;no;2\n",
        )
        .unwrap();
        let form = open(&mut app, id, &schema, None);
        choose(&mut app, &form, &path);
        app.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.set_key(0, true, window, cx);
                let new = form.job(cx).unwrap().create.unwrap();
                let types: Vec<_> = new.columns.iter().map(|c| c.type_name.as_str()).collect();
                let wanted = ["varchar(255)", "date", "boolean", "decimal(38, 10)"];
                assert_eq!(types, wanted);
                assert!(form.submit(cx));
            });
        });
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");

        std::fs::write(&path, "Sku;Price\na;9\nc;x\nd;4\n").unwrap();
        let form = open(&mut app, id, &schema, Some("stock"));
        app.wait(|_, cx| form.read(cx).details.is_some());
        choose(&mut app, &form, &path);
        app.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.mode.select(Mode::Update, window, cx);
                form.skip_errors = true;
                assert!(form.submit(cx));
            });
        });
        let done = outcome(&mut app);
        assert!(
            matches!(&done, EntryState::Partial(text) if text.contains("2 rows")),
            "{done:?}"
        );
        finish(&mut app, id, &schema);
    }

    #[gpui_kit::test]
    fn without_a_file_nothing_starts(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let form = open(&mut app, Uuid::new_v4(), "public", None);
        assert!(!app.update(|_, cx| form.update(cx, ImportForm::submit)));
        assert!(app.update(|_, cx| form.read(cx).error.is_some()));
    }
}
