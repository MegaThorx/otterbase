//! The dialog for writing rows to files.

use std::path::Path;

use gpui_kit::{
    assets::IconName,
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
    dialect::Risk,
    transfer::{
        Compression, CsvOptions, ExcelOptions, Export, ExportFormat, IfExists, InsertOptions, Job,
        JsonOptions, JsonShape, Source, Target, export_loaded, is_folder, preview_loaded,
        suggest_name,
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    parts::{self, PathEvent, PathField, Pick, PickItem, PickList, Picked, home},
    run,
};
use crate::{
    registry::Setting,
    state::State,
    ui::{self, Choice, Letters as _, grid::LoadedRows, size},
};

/// So many rows are shown before the export.
const PREVIEW_ROWS: usize = 30;

/// What was chosen last, for the next time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    kind: Kind,
    csv: CsvOptions,
    insert: InsertOptions,
    excel: ExcelOptions,
    without_names: bool,
    compression: Compression,
    folder: Option<std::path::PathBuf>,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            kind: Kind::Csv,
            csv: CsvOptions::default(),
            insert: InsertOptions::default(),
            excel: ExcelOptions::default(),
            without_names: false,
            compression: Compression::None,
            folder: None,
        }
    }
}

static KEPT: Setting<Option<Kept>> = Setting::new("transfer.export", None);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Csv,
    Json,
    JsonLines,
    Sql,
    Excel,
}

const KINDS: [(Kind, &str); 5] = [
    (Kind::Csv, "CSV"),
    (Kind::Json, "JSON"),
    (Kind::JsonLines, "JSON lines"),
    (Kind::Sql, "SQL"),
    (Kind::Excel, "Excel"),
];

const DELIMITERS: [(char, &str); 4] = [
    (',', "Comma"),
    (';', "Semicolon"),
    ('\t', "Tab"),
    ('|', "Vertical line"),
];

/// What the dialog is about.
#[allow(clippy::large_enum_variant, reason = "there is only ever one")]
pub enum Subject {
    /// Any of these, with those ticked that were asked for.
    Tables(Vec<(ObjectName, bool)>),
    /// The result of a query, or of a table with a filter.
    Rows {
        title: SharedString,
        source: Source,
        loaded: Option<LoadedRows>,
    },
}

struct ExportForm {
    connection: Uuid,
    tables: Option<Entity<PickList<ObjectName>>>,
    source: Option<Source>,
    loaded: Option<LoadedRows>,
    title: SharedString,
    /// Takes the rows on the screen instead of asking the server.
    use_loaded: bool,
    /// Why the rows on the screen can't be used.
    is_cut: bool,
    /// Asking again does more than read.
    is_risky: bool,
    kind: Choice<Kind>,
    delimiter: Choice<char>,
    compression: Choice<Compression>,
    null: Entity<InputState>,
    batch: Entity<InputState>,
    kept: Kept,
    path: Entity<PathField>,
    /// The name wasn't typed, so it follows the format.
    named: Option<String>,
    exists: bool,
    replace: bool,
    looking: Task<()>,
    error: Option<SharedString>,
    preview: Result<SharedString, SharedString>,
    previewing: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

pub fn show(connection: Uuid, subject: Subject, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| ExportForm::new(connection, subject, window, cx));
    open(form, window, cx);
}

fn open(form: Entity<ExportForm>, window: &mut Window, cx: &mut App) {
    let start = form.read(cx).path.clone();
    let about = form.read(cx).about(cx);
    let (submitted, scheduled) = (form.clone(), form.clone());
    let drawer = ui::Drawer::new("Export", move |_, _| form.clone())
        .about(about)
        .left(move |_, _| {
            let form = scheduled.clone();
            run::schedule_button(move |cx| form.update(cx, ExportForm::submit))
        })
        .buttons(|_, _| ui::drawer_buttons("Export"))
        .on_ok(move |_, cx| submitted.update(cx, ExportForm::submit));
    ui::open_drawer(drawer, window, cx);
    start.update(cx, |path, cx| {
        path.input().clone().update(cx, |i, cx| i.focus(window, cx))
    });
    ui::hold_focus(window, cx);
}

/// `None` for a name that says nothing about what is in the file.
fn by_ending(name: &str) -> Option<(Kind, Option<char>, Compression)> {
    let path = Path::new(name);
    let compression = Compression::of(path);
    let inner = match compression {
        Compression::None => path,
        _ => Path::new(path.file_stem()?),
    };
    let ending = inner.extension()?.to_str()?.to_ascii_lowercase();
    let (kind, delimiter) = match ending.as_str() {
        "csv" => (Kind::Csv, None),
        "tsv" | "tab" => (Kind::Csv, Some('\t')),
        "json" => (Kind::Json, None),
        "jsonl" | "ndjson" => (Kind::JsonLines, None),
        "sql" => (Kind::Sql, None),
        "xlsx" if compression == Compression::None => (Kind::Excel, None),
        _ => return None,
    };
    Some((kind, delimiter, compression))
}

impl ExportForm {
    fn new(
        connection: Uuid,
        subject: Subject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kept = KEPT.get(cx).unwrap_or_default();
        let mut choice = |options: &[(Kind, &'static str)]| {
            Choice::new(options.iter().map(|(v, t)| (*v, (*t).into())), window, cx)
        };
        let kind = choice(&KINDS);
        kind.select(kept.kind, window, cx);
        let delimiter = Choice::new(DELIMITERS.map(|(v, t)| (v, t.into())), window, cx);
        delimiter.select(kept.csv.delimiter, window, cx);
        let compressions = [
            (Compression::None, "None"),
            (Compression::Gzip, "gzip"),
            (Compression::Zstd, "Zstandard"),
        ];
        let compression = Choice::new(compressions.map(|(v, t)| (v, t.into())), window, cx);
        compression.select(kept.compression, window, cx);
        let null = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Nothing between the separators")
                .default_value(kept.csv.null.clone())
        });
        let batch = cx.new(|cx| {
            InputState::new(window, cx).default_value(kept.insert.rows_per_statement.to_string())
        });
        let path = cx.new(|cx| PathField::new("File", Pick::Save, "~/orders.csv", window, cx));
        let mut subscriptions = Vec::new();
        for input in [&null, &batch] {
            subscriptions.push(cx.subscribe(input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.changed(cx);
                }
            }));
        }
        subscriptions.push(cx.observe_in(kind.state(), window, |this, _, window, cx| {
            this.follow(window, cx);
        }));
        subscriptions.push(
            cx.observe_in(delimiter.state(), window, |this, _, window, cx| {
                this.follow(window, cx);
            }),
        );
        subscriptions.push(
            cx.observe_in(compression.state(), window, |this, _, window, cx| {
                this.follow(window, cx);
            }),
        );
        subscriptions.push(
            cx.subscribe_in(&path, window, |this, _, event, window, cx| {
                this.error = None;
                this.obey(window, cx);
                if matches!(event, PathEvent::Settled) {
                    this.look(cx);
                }
                cx.notify();
            }),
        );
        let (mut tables, mut source, mut loaded, mut title) = (None, None, None, "".into());
        match subject {
            Subject::Tables(all) => {
                let list = cx.new(|cx| PickList::new("Tables", window, cx));
                list.update(cx, |list, cx| {
                    let item = |(name, picked): (ObjectName, bool)| PickItem {
                        name: name.name.clone().into(),
                        detail: name.schema.clone().into(),
                        icon: IconName::Table2,
                        picked,
                        value: name,
                    };
                    list.set_items(all.into_iter().map(item).collect(), cx);
                });
                subscriptions.push(cx.subscribe_in(
                    &list,
                    window,
                    |this, _, _: &Picked, window, cx| {
                        this.follow(window, cx);
                    },
                ));
                tables = Some(list);
            }
            Subject::Rows {
                title: name,
                source: from,
                loaded: rows,
            } => (source, loaded, title) = (Some(from), rows, name),
        }
        let dialect = ui::dialect(connection, cx);
        let is_risky = match (&source, dialect) {
            (Some(Source::Query { sql, .. }), Some(dialect)) => dialect.risk(sql) != Risk::Reads,
            _ => false,
        };
        let is_cut = loaded.as_ref().is_some_and(LoadedRows::is_cut);
        let is_whole = loaded
            .as_ref()
            .is_some_and(|rows| !rows.has_more && !is_cut);
        let mut this = Self {
            connection,
            tables,
            source,
            use_loaded: (is_whole || is_risky) && loaded.is_some() && !is_cut,
            is_cut,
            is_risky,
            loaded,
            title,
            kind,
            delimiter,
            compression,
            null,
            batch,
            kept,
            path,
            named: None,
            exists: false,
            replace: false,
            looking: Task::ready(()),
            error: None,
            preview: Ok(SharedString::default()),
            previewing: None,
            _subscriptions: subscriptions,
        };
        this.follow(window, cx);
        this
    }

    fn format(&self, cx: &App) -> ExportFormat {
        let json = |shape| {
            ExportFormat::Json(JsonOptions {
                shape,
                without_names: self.kept.without_names,
            })
        };
        match self.kind.value(cx).unwrap_or(Kind::Csv) {
            Kind::Csv => ExportFormat::Csv(CsvOptions {
                delimiter: self.delimiter.value(cx).unwrap_or(','),
                null: self.null.read(cx).value().to_string(),
                ..self.kept.csv.clone()
            }),
            Kind::Json => json(JsonShape::Array),
            Kind::JsonLines => json(JsonShape::Lines),
            Kind::Sql => ExportFormat::Sql(InsertOptions {
                rows_per_statement: parts::text(&self.batch, cx)
                    .and_then(|rows| rows.parse().ok())
                    .unwrap_or(0),
                definitions: self.kept.insert.definitions && self.can_define(),
                ..self.kept.insert.clone()
            }),
            Kind::Excel => ExportFormat::Excel(self.kept.excel.clone()),
        }
    }

    /// Only tables have a definition.
    fn can_define(&self) -> bool {
        let is_table = matches!(self.source, Some(Source::Table { .. }));
        self.tables.is_some() || (is_table && !self.use_loaded)
    }

    fn job(&self, cx: &App) -> Export {
        let sources = match (&self.tables, &self.source) {
            (Some(tables), _) => {
                let picked = tables.read(cx).picked().cloned();
                picked.map(Source::table).collect()
            }
            (None, Some(source)) => vec![source.clone()],
            (None, None) => Vec::new(),
        };
        let format = self.format(cx);
        let is_excel = matches!(format, ExportFormat::Excel(_));
        Export {
            sources,
            compression: match is_excel {
                true => Compression::None,
                false => self.compression.value(cx).unwrap_or_default(),
            },
            format,
            target: Target::File(self.path.read(cx).path(cx).unwrap_or_default()),
            if_exists: match self.replace {
                true => IfExists::Replace,
                false => IfExists::Fail,
            },
        }
    }

    /// Something was chosen: the name of the file and the preview follow.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let job = self.job(cx);
        let is_many = job.sources.len() > 1 && !job.format.takes_many();
        let typed = parts::text(self.path.read(cx).input(), cx);
        let is_ours = typed.is_none() || typed == self.named;
        self.path.update(cx, |path, cx| {
            path.set_pick(if is_many { Pick::Folder } else { Pick::Save }, cx);
        });
        if is_ours && !job.sources.is_empty() {
            let folder = self.kept.folder.clone().unwrap_or_else(home);
            let path = folder.join(suggest_name(&job.sources, &job.format, job.compression));
            self.named = Some(path.display().to_string());
            self.path
                .update(cx, |field, cx| field.set_path(&path, window, cx));
        }
        self.changed(cx);
    }

    /// A name was typed: the format is what its ending says.
    fn obey(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = parts::text(self.path.read(cx).input(), cx);
        let Some(name) = typed.filter(|typed| Some(typed) != self.named.as_ref()) else {
            return;
        };
        let Some((kind, delimiter, compression)) = by_ending(&name) else {
            return;
        };
        let was = self.job(cx);
        self.kind.select(kind, window, cx);
        self.compression.select(compression, window, cx);
        if let Some(delimiter) = delimiter {
            self.delimiter.select(delimiter, window, cx);
        }
        let job = self.job(cx);
        if (was.format, was.compression) != (job.format, job.compression) {
            self.changed(cx);
        }
    }

    /// Whether something with this name is there already.
    fn look(&mut self, cx: &mut Context<Self>) {
        self.replace = false;
        let Some(path) = self.path.read(cx).path(cx) else {
            self.exists = false;
            return;
        };
        let is_folder = is_folder(&self.job(cx)).is_some();
        let exists = cx.background_spawn(async move {
            // Files are added to a folder. Each is looked at when it is written.
            path.exists() && !is_folder
        });
        self.looking = cx.spawn(async move |this, cx| {
            let exists = exists.await;
            let _ = this.update(cx, |this, cx| {
                this.exists = exists;
                cx.notify();
            });
        });
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.previewing = None;
        cx.notify();
        let job = self.job(cx);
        if job.sources.is_empty() {
            self.preview = Ok(SharedString::default());
            return;
        }
        if let (true, Some(rows)) = (self.use_loaded, &self.loaded) {
            let Some(dialect) = ui::dialect(self.connection, cx) else {
                return;
            };
            let rows = self.written(rows, &job.format).first(PREVIEW_ROWS);
            let work = cx.background_spawn(async move {
                let (columns, target) = (rows.columns(), rows.target.clone());
                preview_loaded(&job.format, &columns, &target, rows.batches(), dialect)
            });
            self.previewing = Some(cx.spawn(async move |this, cx| {
                let text = work.await;
                let _ = this.update(cx, |this, cx| this.previewed(Ok(text.into()), cx));
            }));
            return;
        }
        if self.is_risky {
            self.preview =
                Err("There is no preview, because this statement changes something.".into());
            return;
        }
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |c, cx| c.open(self.connection, cx));
        self.previewing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(parts::PAUSE).await;
            let result = async {
                let closed = || SharedString::from("The connection was closed.");
                let connection = opened.recv().await.map_err(|_| closed())?;
                let connection = connection.map_err(|error| error.message)?;
                let rows = PREVIEW_ROWS as u64;
                parts::background(move |control| job.preview(&connection, rows, control)).await
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.previewed(result.map(SharedString::from), cx);
            });
        }));
    }

    fn previewed(&mut self, result: Result<SharedString, SharedString>, cx: &mut Context<Self>) {
        self.previewing = None;
        self.preview = result;
        cx.notify();
    }

    fn written(&self, rows: &LoadedRows, format: &ExportFormat) -> LoadedRows {
        match format {
            ExportFormat::Sql(_) => rows.clone().without_computed(),
            _ => rows.clone(),
        }
    }

    /// Whether the dialog can close.
    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let job = self.job(cx);
        let has_batch = !matches!(&job.format, ExportFormat::Sql(o) if o.rows_per_statement == 0);
        self.error = match job.problem() {
            Some(problem) => Some(problem.into()),
            None if !has_batch => Some("Enter how many rows each INSERT gets.".into()),
            None if self.exists && !self.replace => {
                Some("This file exists already. Choose another name, or tick “Replace it”.".into())
            }
            None => None,
        };
        cx.notify();
        if self.error.is_some() {
            return false;
        }
        self.keep(&job, cx);
        let title = match (&self.tables, job.sources.len()) {
            (Some(_), 1) => format!("Export {}", job.sources[0].name()),
            (Some(_), count) => format!("Export {count} tables"),
            _ => format!("Export {}", self.title),
        };
        let connection = self.connection;
        let again = run::again(cx, open, |form, problem, _, cx| {
            form.look(cx);
            form.error = run::problem(problem);
        });
        // Later, the rows that are loaded now are old.
        let use_loaded = self.use_loaded && !run::is_scheduled(cx);
        match (use_loaded, &self.loaded, ui::dialect(connection, cx)) {
            (true, Some(rows), Some(dialect)) => {
                let rows = self.written(rows, &job.format);
                let name = self.title.to_string();
                let connections = State::global(cx).connections.read(cx);
                let profile = connections.profile(connection);
                let profile = profile.map_or(String::new(), |profile| profile.name.clone());
                let begin = move || {
                    otterbase_core::transfer::Running::start(move |control| {
                        let (columns, target) = (rows.columns(), rows.target.clone());
                        let batches = rows.batches();
                        let done =
                            export_loaded(&job, &name, columns, target, batches, dialect, control)?;
                        Ok(done.into())
                    })
                };
                cx.defer(move |cx| run::run_local(title, profile.into(), begin, again, cx));
            }
            _ => cx.defer(move |cx| run::run(title, connection, Job::Export(job), again, cx)),
        }
        true
    }

    fn keep(&mut self, job: &Export, cx: &mut Context<Self>) {
        let mut kept = self.kept.clone();
        kept.kind = self.kind.value(cx).unwrap_or(Kind::Csv);
        match &job.format {
            ExportFormat::Csv(options) => kept.csv = options.clone(),
            ExportFormat::Sql(options) => {
                kept.insert = InsertOptions {
                    definitions: self.kept.insert.definitions,
                    ..options.clone()
                };
            }
            _ => {}
        }
        kept.compression = self.compression.value(cx).unwrap_or_default();
        if let Target::File(path) = &job.target {
            let folder = match is_folder(job) {
                Some(_) => path.parent(),
                None => path.parent().filter(|parent| *parent != Path::new("")),
            };
            kept.folder = folder.map(Path::to_owned);
        }
        KEPT.set(Some(kept), cx);
    }

    fn option(
        &self,
        id: &'static str,
        label: &'static str,
        value: bool,
        change: fn(&mut Kept, bool),
        cx: &mut Context<Self>,
    ) -> Div {
        parts::indented(ui::checkbox(id, label).checked(value).on_click(cx.listener(
            move |this, checked: &bool, _, cx| {
                change(&mut this.kept, *checked);
                this.changed(cx);
            },
        )))
    }

    fn rows_choice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let loaded = self.loaded.as_ref()?;
        let count = ui::count(loaded.len(), "row", "rows");
        let use_loaded = self.use_loaded;
        let button = |id: &'static str, label: String, value: bool| {
            gpui_kit::component::radio::Radio::new(id)
                .label(label)
                .checked(use_loaded == value)
        };
        let view = v_flex()
            .gap_1()
            .child(
                button("loaded", format!("{count} on the screen"), true)
                    .disabled(self.is_cut)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.use_loaded = true;
                        this.follow(window, cx);
                    })),
            )
            .child(
                button("all", "All rows, asked for again".into(), false).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.use_loaded = false;
                        this.follow(window, cx);
                    },
                )),
            );
        let note = match (self.is_cut, self.is_risky && !use_loaded, use_loaded) {
            (true, ..) => Some("Long values are cut on the screen, so they are read again."),
            (_, true, _) => Some("This runs the statement again, and with it what it changes."),
            (_, _, true) if loaded.has_more => Some("There are more rows than were loaded."),
            _ => None,
        };
        Some(
            parts::row(
                "Rows",
                view.children(note.map(|text| parts::note(text, cx))),
            )
            .items_start(),
        )
    }

    fn options(&self, cx: &mut Context<Self>) -> Div {
        let kind = self.kind.value(cx).unwrap_or(Kind::Csv);
        let kept = &self.kept;
        let at = KINDS.iter().position(|(other, _)| *other == kind);
        let form = cx.entity();
        let kinds = ui::segments("kind", KINDS.map(|(_, name)| name), at, {
            move |ix, window, cx| {
                let kind = form.read(cx).kind.state().clone();
                kind.update(cx, |state, cx| {
                    state.set_selected_value(&KINDS[ix].0, window, cx);
                    cx.notify();
                });
            }
        });
        let fields = v_flex().flex_1().min_w_0().gap(size(10.));
        let fields = fields.children(self.rows_choice(cx));
        let checks = v_flex().flex_1().min_w_0().gap(size(10.));
        let (fields, checks) = match kind {
            Kind::Csv => (
                fields
                    .child(parts::row("Separator", self.delimiter.field("Separator")))
                    .child(parts::input("NULL as", &self.null)),
                checks
                    .child(self.option(
                        "header",
                        "Names of the columns first",
                        kept.csv.header,
                        |kept, on| kept.csv.header = on,
                        cx,
                    ))
                    .child(self.option(
                        "quote",
                        "Quotes around every value",
                        kept.csv.quote_all,
                        |kept, on| kept.csv.quote_all = on,
                        cx,
                    ))
                    .child(self.option(
                        "bom",
                        "Mark as UTF-8, for Excel",
                        kept.csv.bom,
                        |kept, on| kept.csv.bom = on,
                        cx,
                    ))
                    .child(self.option(
                        "crlf",
                        "Lines end as on Windows",
                        kept.csv.crlf,
                        |kept, on| kept.csv.crlf = on,
                        cx,
                    )),
            ),
            Kind::Json | Kind::JsonLines => (
                fields,
                checks.child(self.option(
                    "names",
                    "Values only, without names",
                    kept.without_names,
                    |kept, on| kept.without_names = on,
                    cx,
                )),
            ),
            Kind::Sql => (
                fields.child(parts::input("Rows per INSERT", &self.batch)),
                checks
                    .child(self.option(
                        "transaction",
                        "In one transaction",
                        kept.insert.transaction,
                        |kept, on| kept.insert.transaction = on,
                        cx,
                    ))
                    .when(self.can_define(), |page| {
                        page.child(self.option(
                            "definitions",
                            "Create the tables, too",
                            kept.insert.definitions,
                            |kept, on| kept.insert.definitions = on,
                            cx,
                        ))
                    }),
            ),
            Kind::Excel => (
                fields,
                checks
                    .child(self.option(
                        "excel-header",
                        "Names of the columns first",
                        kept.excel.header,
                        |kept, on| kept.excel.header = on,
                        cx,
                    ))
                    .child(self.option(
                        "excel-dates",
                        "Dates as Excel writes them",
                        kept.excel.dates,
                        |kept, on| kept.excel.dates = on,
                        cx,
                    ))
                    .child(parts::note(
                        "Numbers that Excel would round, and those with zeros in front, stay text.",
                        cx,
                    )),
            ),
        };
        let fields = fields.when(kind != Kind::Excel, |fields| {
            fields.child(parts::row(
                "Compression",
                self.compression.field("Compression"),
            ))
        });
        v_flex().gap(size(16.)).child(h_flex().child(kinds)).child(
            h_flex()
                .items_start()
                .gap(size(28.))
                .child(fields)
                .child(checks),
        )
    }

    /// What is written, next to the title.
    fn about(&self, cx: &App) -> SharedString {
        match &self.tables {
            Some(tables) => ui::count(tables.read(cx).picked().count(), "table", "tables").into(),
            None => self.title.clone(),
        }
    }
}

impl Render for ExportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_many = self.path.read(cx).pick() == Pick::Folder;
        let label = if is_many { "Folder" } else { "File" };
        let preview = match &self.preview {
            Ok(text) => parts::text_view("preview", text.clone(), cx).into_any_element(),
            Err(message) => parts::note(message.clone(), cx).into_any_element(),
        };
        let tables = self.tables.clone();
        v_flex()
            .gap(size(12.))
            .children(tables.map(|tables| div().h(px(210.)).child(tables)))
            .child(self.options(cx))
            .child(parts::row(label, self.path.clone()))
            .when(self.exists, |this| {
                let replace = ui::checkbox("replace", "This file exists. Replace it")
                    .checked(self.replace)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.replace = *checked;
                        this.error = None;
                        cx.notify();
                    }));
                this.child(parts::indented(replace))
            })
            .child(parts::problem(self.error.clone(), cx))
            .child(
                h_flex()
                    .h(size(20.))
                    .gap(size(8.))
                    .child(div().part_title().child("Preview"))
                    .when(self.previewing.is_some(), |this| {
                        this.child(Spinner::new().xsmall())
                    }),
            )
            .child(div().h(size(220.)).child(preview))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, TestAppContext};
    use otterbase_core::catalog::ObjectName;
    use otterbase_store::Store;

    use super::{Compression, ExportForm, Kind, Subject, by_ending};
    use crate::{
        features::transfer::run::{
            EntryState,
            testing::{finish, outcome, start},
        },
        tests::TestApp,
    };

    #[gpui_kit::test]
    fn an_existing_file_is_only_replaced_when_asked(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let sql = "create table $schema.t (id int, name text); \
                   insert into $schema.t values (1, 'a,b'), (2, null)";
        let Some((id, schema)) = start(&mut app, sql) else {
            return;
        };
        let path = folder.path().join("t.csv");
        std::fs::write(&path, "old").unwrap();
        let tables = vec![(ObjectName::new(&schema, "t"), true)];
        let form = app.update(|window, cx| {
            cx.new(|cx| ExportForm::new(id, Subject::Tables(tables), window, cx))
        });
        app.update(|window, cx| {
            let input = form.read(cx).path.read(cx).input().clone();
            input.update(cx, |input, cx| {
                input.replace_all(path.display().to_string(), window, cx);
            });
        });
        app.wait(|_, cx| form.read(cx).exists);
        // The ending of a name decides, whatever was chosen before.
        assert_eq!(by_ending("a.b.JSONL.gz").unwrap().2, Compression::Gzip);
        assert!(by_ending("orders").is_none() && by_ending("a.xlsx.gz").is_none());
        for (name, wanted) in [
            ("t.json.zst", (Kind::Json, Compression::Zstd)),
            ("t.csv", (Kind::Csv, Compression::None)),
        ] {
            app.update(|window, cx| {
                let input = form.read(cx).path.read(cx).input().clone();
                let path = folder.path().join(name).display().to_string();
                input.update(cx, |input, cx| input.replace_all(path, window, cx));
            });
            let form = app.update(|_, cx| {
                let form = form.read(cx);
                (form.kind.value(cx).unwrap(), form.job(cx).compression)
            });
            assert_eq!(form, wanted);
        }
        app.wait(|_, cx| form.read(cx).exists);
        assert!(!app.update(|_, cx| form.update(cx, ExportForm::submit)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        app.update(|_, cx| {
            form.update(cx, |form, cx| {
                form.replace = true;
                assert!(form.submit(cx));
            });
        });
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written, "id,name\n1,\"a,b\"\n2,\n");
        // What was chosen is offered the next time.
        let form = app.update(|window, cx| {
            cx.new(|cx| ExportForm::new(id, Subject::Tables(Vec::new()), window, cx))
        });
        app.update(|_, cx| assert_eq!(form.read(cx).kind.value(cx), Some(Kind::Csv)));
        finish(&mut app, id, &schema);
    }

    /// A statement that changes something must not run for a preview.
    #[gpui_kit::test]
    fn a_query_runs_again_only_when_asked(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let sql = "create table $schema.t (id int)";
        let Some((id, schema)) = start(&mut app, sql) else {
            return;
        };
        let mut open = |sql: String| {
            let subject = Subject::Rows {
                title: "result".into(),
                source: super::Source::Query {
                    sql,
                    name: "result".into(),
                    table: None,
                },
                loaded: None,
            };
            app.update(|window, cx| cx.new(|cx| ExportForm::new(id, subject, window, cx)))
        };
        let adds = open(format!("insert into {schema}.t values (1) returning id"));
        let counts = open(format!("select count(*) as n from {schema}.t"));
        let path = folder.path().join("n.csv");
        app.wait(|_, cx| counts.read(cx).previewing.is_none());
        app.update(|window, cx| {
            assert!(adds.read(cx).is_risky && adds.read(cx).preview.is_err());
            assert_eq!(counts.read(cx).preview.as_deref(), Ok("n\n0\n"));
            let input = counts.read(cx).path.read(cx).input().clone();
            let path = path.display().to_string();
            input.update(cx, |input, cx| input.replace_all(path, window, cx));
            assert!(counts.update(cx, ExportForm::submit));
        });
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "n\n0\n");
        finish(&mut app, id, &schema);
    }
}
