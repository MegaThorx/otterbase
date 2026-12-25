//! The dialogs for backups, and for restoring them.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use async_channel::Receiver;
use gpui_kit::{
    assets::IconName,
    component::{
        WindowExt as _, dialog::DialogAction, h_flex, input::InputState, tooltip::Tooltip, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    ConnectionParams, ServerInfo,
    catalog::ObjectName,
    driver,
    transfer::{
        Archive, Backup, BackupFormat, BackupTerms, BackupTools, Content, IfExists, Job, JobError,
        Program, Restore, RestoreErrors, is_archive,
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    parts::{self, PathEvent, PathField, Pick, PickItem, PickList, home},
    run,
};
use crate::{
    registry::Setting,
    state::{State, connections::Opened},
    ui::{self, Choice, NoteKind, size},
};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    format: BackupFormat,
    folder: Option<PathBuf>,
    /// Where the programs are, if not in one of the usual places, by the name
    /// of the one that writes backups.
    program_folders: BTreeMap<String, PathBuf>,
    without_owners: bool,
    without_privileges: bool,
}

static KEPT: Setting<Option<Kept>> = Setting::new("transfer.backup", None);

const CONTENTS: [(Content, &str); 3] = [
    (Content::All, "Definitions and rows"),
    (Content::Definitions, "Definitions only"),
    (Content::Rows, "Rows only"),
];

fn choice<T: Clone + PartialEq + 'static, const N: usize>(
    options: [(T, &'static str); N],
    selected: T,
    window: &mut Window,
    cx: &mut App,
) -> Choice<T> {
    let choice = Choice::new(options.map(|(v, t)| (v, t.into())), window, cx);
    choice.select(selected, window, cx);
    choice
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

/// A number of jobs, 1 if there is none.
fn jobs(input: &Entity<InputState>, cx: &App) -> Result<u32, SharedString> {
    let jobs = parts::text(input, cx).map_or(Ok(1), |text| text.parse());
    let jobs = jobs.ok().filter(|jobs| (1..=64).contains(jobs));
    jobs.ok_or_else(|| "The number of jobs must be between 1 and 64.".into())
}

fn name_of(connection: Uuid, cx: &App) -> String {
    let connections = State::global(cx).connections.read(cx);
    let profile = connections.profile(connection);
    profile.map_or(String::new(), |profile| profile.name.clone())
}

/// Empty if the connection is to a server as a whole.
fn database(connection: Uuid, cx: &App) -> String {
    let connections = State::global(cx).connections.read(cx);
    let profile = connections.profile(connection);
    profile.map_or(String::new(), |profile| profile.params.database.clone())
}

/// What a backup is called after.
fn file_stem(connection: Uuid, cx: &App) -> String {
    let connections = State::global(cx).connections.read(cx);
    let file = connections
        .profile(connection)
        .map(|profile| profile.params.file.clone())
        .filter(|file| !file.is_empty() && file != ConnectionParams::IN_MEMORY);
    match file.as_deref().map(Path::new).and_then(Path::file_stem) {
        Some(stem) => stem.to_string_lossy().into_owned(),
        None => database(connection, cx),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|first| first.to_uppercase());
    first.into_iter().flatten().chain(chars).collect()
}

/// What the backups of a connection's database have.
fn terms(connection: Uuid, cx: &App) -> Option<BackupTerms> {
    let connections = State::global(cx).connections.read(cx);
    let profile = connections.profile(connection)?;
    let driver = driver::by_id(&profile.params.driver)?;
    let tools = driver.backup_tools()?;
    Some(match connections.connection(connection) {
        Some(open) => tools.terms_for(open.server()),
        None => tools.terms(),
    })
}

/// Looks for the program that `find` wants, and tells which one it is or what
/// is missing.
async fn look_for(
    opened: Receiver<Opened>,
    folder: Option<PathBuf>,
    find: fn(&dyn BackupTools, &ServerInfo, Option<&Path>) -> Result<Program, JobError>,
) -> Result<SharedString, SharedString> {
    let closed = || SharedString::from("The connection was closed.");
    let connection = opened.recv().await.map_err(|_| closed())?;
    let connection = connection.map_err(|error| error.message)?;
    parts::background(move |_| {
        let missing = || JobError::invalid("This database has no programs for backups.");
        let tools = connection.driver().backup_tools().ok_or_else(missing)?;
        let program = find(tools, connection.server(), folder.as_deref())?;
        Ok(SharedString::from(format!(
            "Uses {} {} in {}",
            program.path.file_name().unwrap_or_default().display(),
            program.version,
            program.path.parent().unwrap_or(&program.path).display()
        )))
    })
    .await
}

/// Keeps where the user said the programs are, or that it isn't needed.
fn keep_folder(kept: &mut Kept, terms: &BackupTerms, folder: Option<&PathBuf>) {
    match folder {
        Some(folder) => {
            let folder = folder.clone();
            kept.program_folders.insert(terms.dump.to_owned(), folder);
        }
        None => {
            kept.program_folders.remove(terms.dump);
        }
    }
}

/// What a backup has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Everything,
    Schemas,
    Tables,
    /// Everything, but only the definitions of these.
    WithoutRows,
}

struct BackupForm {
    connection: Uuid,
    terms: BackupTerms,
    scope: Choice<Scope>,
    schemas: Entity<PickList<String>>,
    tables: Entity<PickList<ObjectName>>,
    format: Choice<BackupFormat>,
    content: Choice<Content>,
    compression: Choice<Option<u8>>,
    jobs: Entity<InputState>,
    target: Entity<PathField>,
    programs: Entity<PathField>,
    owners: bool,
    privileges: bool,
    inserts: bool,
    clean: bool,
    create: bool,
    exists: bool,
    replace: bool,
    /// The name that was proposed. It follows the format unless it is changed.
    named: Option<String>,
    folder: PathBuf,
    /// Which program does the work, or what is missing.
    program: Option<Result<SharedString, SharedString>>,
    looking: Task<()>,
    finding: Task<()>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

/// `schema` or `table` is what the user pointed at.
pub fn show(
    connection: Uuid,
    schema: Option<String>,
    table: Option<ObjectName>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(terms) = terms(connection, cx) else {
        return;
    };
    let form = cx.new(|cx| BackupForm::new(connection, terms, schema, table, window, cx));
    open(form, window, cx);
}

fn open(form: Entity<BackupForm>, window: &mut Window, cx: &mut App) {
    let about = name_of(form.read(cx).connection, cx);
    let start = form.read(cx).target.clone();
    let (submitted, scheduled) = (form.clone(), form.clone());
    let drawer = ui::Drawer::new("Back up", move |_, _| form.clone())
        .about(about)
        .width(880.)
        .stays()
        .left(move |_, _| {
            let form = scheduled.clone();
            run::schedule_button(move |cx| form.update(cx, BackupForm::submit))
        })
        .buttons(|_, _| ui::drawer_buttons("Back up"))
        .on_ok(move |_, cx| submitted.update(cx, BackupForm::submit));
    ui::open_drawer(drawer, window, cx);
    start.update(cx, |path, cx| {
        path.input().clone().update(cx, |i, cx| i.focus(window, cx))
    });
    ui::hold_focus(window, cx);
}

impl BackupForm {
    fn new(
        connection: Uuid,
        terms: BackupTerms,
        schema: Option<String>,
        table: Option<ObjectName>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kept = KEPT.get(cx).unwrap_or_default();
        let catalog = State::global(cx).catalogs.read(cx).catalog(connection);
        let schemas = cx.new(|cx| PickList::new(capitalized(terms.schemas), window, cx));
        let tables = cx.new(|cx| PickList::new("Tables", window, cx));
        if let Some(catalog) = &catalog {
            let users = catalog.schemas.iter().filter(|schema| !schema.system);
            let items = users.map(|found| PickItem {
                name: found.name.clone().into(),
                detail: SharedString::default(),
                icon: IconName::Layers,
                picked: schema.as_ref() == Some(&found.name),
                value: found.name.clone(),
            });
            schemas.update(cx, |list, cx| list.set_items(items.collect(), cx));
            let items = super::tables(catalog).into_iter().map(|name| PickItem {
                name: name.name.clone().into(),
                detail: name.schema.clone().into(),
                icon: IconName::Table2,
                picked: table.as_ref() == Some(&name),
                value: name,
            });
            tables.update(cx, |list, cx| list.set_items(items.collect(), cx));
        }
        let is_all = terms.schemas == "databases" && database(connection, cx).is_empty();
        let everything = match is_all {
            true => "All databases",
            false => "The whole database",
        };
        let scopes = [
            (Scope::Everything, everything.into()),
            (Scope::Schemas, format!("Some {}", terms.schemas).into()),
            (Scope::Tables, "Some tables".into()),
            (Scope::WithoutRows, "All, without the rows of some".into()),
        ];
        let start = match (&schema, &table) {
            (_, Some(_)) => Scope::Tables,
            (Some(_), None) => Scope::Schemas,
            (None, None) => Scope::Everything,
        };
        let scope = Choice::new(scopes, window, cx);
        scope.select(start, window, cx);
        let formats = [
            (
                BackupFormat::Custom,
                match terms.copies_file {
                    true => "A copy of the database",
                    false => "One file, to restore from",
                },
            ),
            (BackupFormat::Directory, "Folder, written by several jobs"),
            (BackupFormat::Tar, "Tar file"),
            (BackupFormat::Sql, "SQL script"),
        ];
        let formats = formats.into_iter();
        let formats = formats.filter(|(format, _)| terms.formats.contains(format));
        let format = Choice::new(formats.map(|(v, t)| (v, t.into())), window, cx);
        let usual = match terms.formats.contains(&kept.format) {
            true => kept.format,
            false => terms.formats[0],
        };
        format.select(usual, window, cx);
        let content = choice(CONTENTS, Content::All, window, cx);
        let levels = [
            (None, "As usual for the format"),
            (Some(0), "None"),
            (Some(1), "Fast"),
            (Some(6), "Good"),
            (Some(9), "Best, but slow"),
        ];
        let compression = choice(levels, None, window, cx);
        let target = cx.new(|cx| PathField::new("File", Pick::Save, "~/backup.dump", window, cx));
        let programs = cx
            .new(|cx| PathField::new("Programs", Pick::Folder, "Found automatically", window, cx));
        if let Some(folder) = kept.program_folders.get(terms.dump) {
            let input = programs.read(cx).input().clone();
            parts::set(&input, folder.display().to_string(), window, cx);
        }
        let mut subscriptions = vec![
            cx.subscribe(&target, |this, _, event, cx| {
                this.error = None;
                if matches!(event, PathEvent::Settled) {
                    this.look(cx);
                }
                cx.notify();
            }),
            cx.subscribe(&programs, |this, _, event, cx| {
                if matches!(event, PathEvent::Settled) {
                    this.find(cx);
                }
            }),
            cx.observe_in(format.state(), window, |this, _, window, cx| {
                this.rename(window, cx)
            }),
        ];
        let state = scope.state().clone();
        subscriptions.push(cx.observe(&state, |_, _, cx| cx.notify()));
        let mut this = Self {
            connection,
            terms,
            scope,
            schemas,
            tables,
            format,
            content,
            compression,
            jobs: field("4", "1", window, cx),
            target,
            programs,
            owners: !kept.without_owners,
            privileges: !kept.without_privileges,
            inserts: false,
            // Restoring a script can't do that by itself.
            clean: terms.formats == [BackupFormat::Sql],
            create: false,
            exists: false,
            replace: false,
            named: None,
            folder: kept.folder.unwrap_or_else(home),
            program: None,
            looking: Task::ready(()),
            finding: Task::ready(()),
            error: None,
            _subscriptions: subscriptions,
        };
        this.rename(window, cx);
        this.find(cx);
        this
    }

    fn format(&self, cx: &App) -> BackupFormat {
        self.format.value(cx).unwrap_or_default()
    }

    /// Whether it is the whole database, page by page.
    fn is_copy(&self, cx: &App) -> bool {
        self.terms.copies_file && self.format(cx) == BackupFormat::Custom
    }

    fn scope(&self, cx: &App) -> Scope {
        match self.is_copy(cx) && self.scope.value(cx) != Some(Scope::Schemas) {
            true => Scope::Everything,
            false => self.scope.value(cx).unwrap_or(Scope::Everything),
        }
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let format = self.format(cx);
        self.target.update(cx, |target, cx| {
            // A folder must not be there yet, so it is a name to save under.
            target.set_pick(Pick::Save, cx);
        });
        let typed = parts::text(self.target.read(cx).input(), cx);
        if typed.is_some() && typed != self.named {
            return;
        }
        let database = file_stem(self.connection, cx);
        let safe = |c: char| {
            if c.is_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        };
        let database: String = match &*database {
            "" => "database".into(),
            name => name.chars().map(safe).collect(),
        };
        let extension = match format {
            BackupFormat::Custom if self.terms.copies_file => ".db",
            BackupFormat::Custom => ".dump",
            BackupFormat::Directory => "",
            BackupFormat::Tar => ".tar",
            BackupFormat::Sql => ".sql",
        };
        let today = ui::today();
        let path = self.folder.join(format!("{database}-{today}{extension}"));
        self.named = Some(path.display().to_string());
        self.target
            .update(cx, |target, cx| target.set_path(&path, window, cx));
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        self.replace = false;
        let Some(path) = self.target.read(cx).path(cx) else {
            self.exists = false;
            return;
        };
        let exists = cx.background_spawn(async move { path.exists() });
        self.looking = cx.spawn(async move |this, cx| {
            let exists = exists.await;
            let _ = this.update(cx, |this, cx| {
                this.exists = exists;
                cx.notify();
            });
        });
    }

    /// Looks for a program that fits the server.
    fn find(&mut self, cx: &mut Context<Self>) {
        self.program = None;
        let folder = self.programs.read(cx).path(cx);
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |c, cx| c.open(self.connection, cx));
        self.finding = cx.spawn(async move |this, cx| {
            let found = look_for(opened, folder, |tools, server, folder| {
                tools.find_for(server, folder)
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                // Which of the relatives it is, is known by now.
                this.terms = terms(this.connection, cx).unwrap_or(this.terms);
                this.program = Some(found);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn job(&self, cx: &App) -> Result<Backup, SharedString> {
        let format = self.format(cx);
        let scope = self.scope(cx);
        let schemas: Vec<_> = self.schemas.read(cx).picked().cloned().collect();
        let tables: Vec<_> = self.tables.read(cx).picked().cloned().collect();
        let is_empty = match scope {
            Scope::Everything => false,
            Scope::Schemas => schemas.is_empty(),
            Scope::Tables | Scope::WithoutRows => tables.is_empty(),
        };
        if is_empty {
            return Err("Tick what to back up, or choose the whole database.".into());
        }
        let is_sql = format == BackupFormat::Sql;
        let content = match self.is_copy(cx) {
            true => Content::All,
            false => self.content.value(cx).unwrap_or_default(),
        };
        let job = Backup {
            format,
            if_exists: match self.replace {
                true => IfExists::Replace,
                false => IfExists::Fail,
            },
            schemas: if scope == Scope::Schemas {
                schemas
            } else {
                Vec::new()
            },
            tables: match scope {
                Scope::Tables => tables.clone(),
                _ => Vec::new(),
            },
            exclude_rows: match scope {
                Scope::WithoutRows => tables,
                _ => Vec::new(),
            },
            content,
            owners: self.owners,
            privileges: self.privileges,
            inserts: self.inserts && is_sql,
            clean: self.clean && is_sql && content != Content::Rows,
            create_database: self.create && is_sql,
            compression: match format {
                BackupFormat::Tar | BackupFormat::Sql => None,
                BackupFormat::Custom if self.terms.copies_file => None,
                _ => self.compression.value(cx).flatten(),
            },
            jobs: match format {
                BackupFormat::Directory => jobs(&self.jobs, cx)?,
                _ => 1,
            },
            programs: self.programs.read(cx).path(cx),
            ..Backup::new(self.target.read(cx).path(cx).unwrap_or_default())
        };
        match job.problem() {
            Some(problem) => Err(problem.into()),
            None if self.exists && !self.replace => {
                Err("This exists already. Choose another name, or tick “Replace it”.".into())
            }
            None => Ok(job),
        }
    }

    /// Whether the dialog can close.
    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        let missing = self.program.as_ref().and_then(|found| found.clone().err());
        let job = match (missing, self.job(cx)) {
            // The reason is on show already, further up.
            (Some(_), _) => Err("Without the program there is no backup.".into()),
            (None, job) => job,
        };
        let job = match job {
            Ok(job) => job,
            Err(error) => {
                self.error = Some(error);
                return false;
            }
        };
        let mut kept = KEPT.get(cx).unwrap_or_default();
        kept.format = job.format;
        kept.folder = job.target.parent().map(ToOwned::to_owned);
        kept.without_owners = !job.owners;
        kept.without_privileges = !job.privileges;
        keep_folder(&mut kept, &self.terms, job.programs.as_ref());
        KEPT.set(Some(kept), cx);
        let connection = self.connection;
        let again = run::again(cx, open, |form, problem, _, cx| {
            form.look(cx);
            form.error = run::problem(problem);
        });
        cx.defer(move |cx| run::run("Back up", connection, Job::Backup(job), again, cx));
        true
    }

    fn tick(
        &self,
        id: &'static str,
        label: &'static str,
        value: bool,
        change: fn(&mut Self, bool),
        cx: &mut Context<Self>,
    ) -> Div {
        parts::indented(ui::checkbox(id, label).checked(value).on_click(cx.listener(
            move |this, checked: &bool, _, cx| {
                change(this, *checked);
                this.error = None;
                cx.notify();
            },
        )))
    }
}

fn program_note(program: Option<&Result<SharedString, SharedString>>, name: &str, cx: &App) -> Div {
    match program {
        None => parts::hint(format!("Looking for {name}…"), cx),
        Some(Ok(found)) => ui::note(NoteKind::Info, found.clone(), cx),
        Some(Err(missing)) => ui::note(NoteKind::Danger, missing.clone(), cx),
    }
}

impl Render for BackupForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let format = self.format(cx);
        let is_sql = format == BackupFormat::Sql;
        let terms = self.terms;
        let is_copy = self.is_copy(cx);
        let left = v_flex()
            .child(parts::row("Format", self.format.field("Format")))
            .child(parts::row(
                if format == BackupFormat::Directory {
                    "Folder"
                } else {
                    "File"
                },
                self.target.clone(),
            ))
            .when(self.exists, |left| {
                left.child(self.tick(
                    "replace",
                    "This exists. Replace it",
                    self.replace,
                    |this, on| this.replace = on,
                    cx,
                ))
            })
            .when(
                terms.formats == [BackupFormat::Sql] || terms.copies_file && is_sql,
                |left| {
                    left.child(parts::hint(
                        "With .gz or .zst at the end, it is compressed.",
                        cx,
                    ))
                },
            )
            .when(!is_copy, |left| {
                left.child(parts::row("Content", self.content.field("Content")))
            })
            .when(
                matches!(format, BackupFormat::Custom | BackupFormat::Directory) && !is_copy,
                |left| {
                    left.child(parts::row(
                        "Compression",
                        self.compression.field("Compression"),
                    ))
                },
            )
            .when(format == BackupFormat::Directory, |left| {
                left.child(parts::input("Jobs", &self.jobs))
            })
            .when(!terms.owners.is_empty(), |left| {
                left.child(self.tick(
                    "owners",
                    terms.owners,
                    self.owners,
                    |this, on| this.owners = on,
                    cx,
                ))
            })
            .when(terms.has_privileges, |left| {
                left.child(self.tick(
                    "privileges",
                    "Who may do what",
                    self.privileges,
                    |this, on| this.privileges = on,
                    cx,
                ))
            })
            .when(is_sql, |left| {
                left.when(!terms.inserts.is_empty(), |left| {
                    left.child(self.tick(
                        "inserts",
                        terms.inserts,
                        self.inserts,
                        |this, on| this.inserts = on,
                        cx,
                    ))
                })
                .child(self.tick(
                    "clean",
                    "Remove what is there first",
                    self.clean,
                    |this, on| this.clean = on,
                    cx,
                ))
                .when(!terms.copies_file, |left| {
                    left.child(self.tick(
                        "create",
                        "Create the database",
                        self.create,
                        |this, on| this.create = on,
                        cx,
                    ))
                })
            })
            .when(!terms.copies_file, |left| {
                left.child(parts::row(
                    format!("{} in", terms.dump),
                    self.programs.clone(),
                ))
                .child(program_note(self.program.as_ref(), terms.dump, cx))
            });
        let list = match self.scope(cx) {
            Scope::Everything if is_copy => parts::empty(
                "Exactly the same database in another file. It can be opened like any other, and \
                 others can go on writing meanwhile.",
                false,
                cx,
            )
            .into_any_element(),
            Scope::Everything => parts::empty(
                format!("Everything in there is backed up. {}", terms.left_out),
                false,
                cx,
            )
            .into_any_element(),
            Scope::Schemas => self.schemas.clone().into_any_element(),
            Scope::Tables | Scope::WithoutRows => self.tables.clone().into_any_element(),
        };
        let right = v_flex()
            .when(!is_copy, |right| {
                right.child(
                    h_flex()
                        .flex_shrink_0()
                        .child(parts::heading("What to back up"))
                        .child(ui::gap())
                        .child(
                            div()
                                .w(size(220.))
                                .child(self.scope.field("What to back up")),
                        ),
                )
            })
            .child(div().flex_1().min_h_0().child(list));
        parts::two_columns(370., left, right, self.error.clone(), window, cx)
    }
}

struct RestoreForm {
    connection: Uuid,
    terms: BackupTerms,
    file: Entity<PathField>,
    /// `None` while there is no file that can be read. An empty one stands for
    /// SQL, which can only be restored as a whole.
    archive: Option<Archive>,
    is_sql: bool,
    /// Whether the file was found.
    is_there: bool,
    /// The archive is a database, which replaces the one that is there.
    is_copy: bool,
    /// The user was told what this replaces.
    is_warned: bool,
    items: Entity<PickList<i32>>,
    content: Choice<Content>,
    on_error: Choice<RestoreErrors>,
    clean: bool,
    owners: bool,
    privileges: bool,
    disable_triggers: bool,
    jobs: Entity<InputState>,
    programs: Entity<PathField>,
    /// Which program does the work, or what is missing. Only looked for where
    /// it is needed for every backup.
    program: Option<Result<SharedString, SharedString>>,
    finding: Task<()>,
    reading: Option<Task<()>>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

pub fn restore(connection: Uuid, window: &mut Window, cx: &mut App) {
    let Some(terms) = terms(connection, cx) else {
        return;
    };
    let form = cx.new(|cx| RestoreForm::new(connection, terms, window, cx));
    open_restore(form, window, cx);
}

fn open_restore(form: Entity<RestoreForm>, window: &mut Window, cx: &mut App) {
    let about = format!("into {}", name_of(form.read(cx).connection, cx));
    let start = form.read(cx).file.clone();
    let (submitted, scheduled) = (form.clone(), form.clone());
    let drawer = ui::Drawer::new("Restore", move |_, _| form.clone())
        .about(about)
        .width(900.)
        .stays()
        .left(move |_, _| {
            let form = scheduled.clone();
            run::schedule_button(move |cx| form.update(cx, RestoreForm::submit))
        })
        .buttons(|_, _| {
            let cancel = ui::plain_button("cancel", "Cancel");
            h_flex()
                .gap(size(8.))
                .child(cancel.on_click(|_, window, cx| window.close_dialog(cx)))
                .child(DialogAction::new().child(ui::danger_button("ok", "Restore")))
        })
        .on_ok(move |_, cx| submitted.update(cx, RestoreForm::submit));
    ui::open_drawer(drawer, window, cx);
    start.update(cx, |path, cx| {
        path.input().clone().update(cx, |i, cx| i.focus(window, cx))
    });
    ui::hold_focus(window, cx);
}

fn icon_of(kind: &str) -> IconName {
    match kind {
        "TABLE" | "TABLE DATA" | "TABLE ATTACH" => IconName::Table2,
        "SCHEMA" => IconName::Layers,
        "VIEW" | "MATERIALIZED VIEW" => IconName::Eye,
        "INDEX" | "INDEX ATTACH" => IconName::ListTree,
        kind if kind.contains("CONSTRAINT") => IconName::KeyRound,
        kind if kind.starts_with("SEQUENCE") => IconName::ListOrdered,
        _ => IconName::File,
    }
}

impl RestoreForm {
    fn new(
        connection: Uuid,
        terms: BackupTerms,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kept = KEPT.get(cx).unwrap_or_default();
        let example = match terms.formats[0] {
            BackupFormat::Sql => "~/backup.sql",
            _ if terms.copies_file => "~/backup.db",
            _ => "~/backup.dump",
        };
        let file = cx.new(|cx| PathField::new("Backup", Pick::Open, example, window, cx));
        if let Some(folder) = &kept.folder {
            let input = file.read(cx).input().clone();
            parts::set(&input, format!("{}/", folder.display()), window, cx);
        }
        let programs = cx
            .new(|cx| PathField::new("Programs", Pick::Folder, "Found automatically", window, cx));
        if let Some(folder) = kept.program_folders.get(terms.dump) {
            let input = programs.read(cx).input().clone();
            parts::set(&input, folder.display().to_string(), window, cx);
        }
        let errors = [
            (RestoreErrors::TakeBack, "Take everything back"),
            (RestoreErrors::Stop, "Stop there"),
            (RestoreErrors::Skip, "Go on with the rest"),
        ];
        let errors = errors.into_iter();
        let errors = errors.filter(|(it, _)| terms.takes_back || *it != RestoreErrors::TakeBack);
        let on_error = Choice::new(errors.map(|(v, t)| (v, t.into())), window, cx);
        let usual = match terms.takes_back {
            true => RestoreErrors::TakeBack,
            false => RestoreErrors::Stop,
        };
        on_error.select(usual, window, cx);
        let subscriptions = vec![
            cx.subscribe(&file, |this, _, event, cx| {
                this.error = None;
                if matches!(event, PathEvent::Settled) {
                    this.read(cx);
                }
            }),
            cx.subscribe(&programs, |this, _, event, cx| {
                if matches!(event, PathEvent::Settled) {
                    this.error = None;
                    this.read(cx);
                    this.find(cx);
                }
            }),
        ];
        let mut this = Self {
            connection,
            terms,
            file,
            archive: None,
            is_sql: terms.formats == [BackupFormat::Sql],
            is_there: false,
            is_copy: false,
            is_warned: false,
            items: cx.new(|cx| PickList::new("Objects", window, cx)),
            content: choice(CONTENTS, Content::All, window, cx),
            on_error,
            clean: false,
            owners: !kept.without_owners,
            privileges: !kept.without_privileges,
            disable_triggers: false,
            jobs: field("1", "1", window, cx),
            programs,
            program: None,
            finding: Task::ready(()),
            reading: None,
            error: None,
            _subscriptions: subscriptions,
        };
        this.find(cx);
        this
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        self.program = None;
        if !self.terms.runs_scripts {
            return;
        }
        let folder = self.programs.read(cx).path(cx);
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |c, cx| c.open(self.connection, cx));
        self.finding = cx.spawn(async move |this, cx| {
            let found = look_for(opened, folder, |tools, server, folder| {
                tools.find_restore(server, folder)
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                // Which of the relatives it is, is known by now.
                this.terms = terms(this.connection, cx).unwrap_or(this.terms);
                this.program = Some(found);
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Lists what is in the backup.
    fn read(&mut self, cx: &mut Context<Self>) {
        self.reading = None;
        self.archive = None;
        self.is_there = false;
        self.is_copy = false;
        self.is_warned = false;
        self.is_sql = self.terms.formats == [BackupFormat::Sql];
        cx.notify();
        let Some(path) = self.file.read(cx).path(cx) else {
            return;
        };
        let folder = self.programs.read(cx).path(cx);
        let connections = State::global(cx).connections.read(cx);
        let profile = connections.profile(self.connection);
        let driver = profile.and_then(|profile| driver::by_id(&profile.params.driver));
        let Some(tools) = driver.and_then(|driver| driver.backup_tools()) else {
            self.error = Some("Backups aren't supported here.".into());
            return;
        };
        self.reading = Some(cx.spawn(async move |this, cx| {
            let found = parts::background(move |control| {
                // While it is still being typed. A folder can be a backup.
                if !path.is_file() && !path.join("toc.dat").is_file() {
                    return Ok(None);
                }
                if !is_archive(&path)? {
                    return Ok(Some(None));
                }
                tools
                    .contents(&path, folder.as_deref(), control)
                    .map(|archive| Some(Some(archive)))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match found {
                    Ok(Some(Some(archive))) => this.take(archive, cx),
                    Ok(Some(None)) => (this.is_sql, this.is_there) = (true, true),
                    Ok(None) => {}
                    Err(error) => (this.error, this.is_there) = (Some(error), true),
                }
                cx.notify();
            });
        }));
    }

    fn take(&mut self, archive: Archive, cx: &mut Context<Self>) {
        let items = archive.items.iter().map(|item| PickItem {
            value: item.id,
            name: match item.schema.is_empty() {
                true => item.name.clone().into(),
                false => format!("{}.{}", item.schema, item.name).into(),
            },
            detail: item.kind.to_lowercase().into(),
            icon: icon_of(&item.kind),
            picked: true,
        });
        let items: Vec<_> = items.collect();
        self.items.update(cx, |list, cx| list.set_items(items, cx));
        self.is_copy = archive.restored_by.is_some();
        self.archive = Some(archive);
    }

    fn job(&self, cx: &App) -> Result<Restore, SharedString> {
        let file = self.file.read(cx).path(cx).ok_or("Choose a backup.")?;
        if self.reading.is_some() {
            return Err("The backup is still being looked at.".into());
        }
        if self.archive.is_none() && !self.is_there {
            return Err("There is no such file.".into());
        }
        if self.is_sql {
            return Ok(Restore {
                on_error: self.on_error.value(cx).unwrap_or(RestoreErrors::Stop),
                programs: self.programs.read(cx).path(cx),
                ..Restore::new(file)
            });
        }
        if self.archive.is_none() {
            return Err("This isn't a backup that can be read.".into());
        }
        if self.is_copy {
            // The second click has agreed to that, see `warning`.
            return Ok(Restore {
                clean: true,
                ..Restore::new(file)
            });
        }
        let list = self.items.read(cx);
        let picked: Vec<_> = list.picked().copied().collect();
        let job = Restore {
            items: (picked.len() < list.items().len()).then_some(picked),
            content: self.content.value(cx).unwrap_or_default(),
            clean: self.clean,
            owners: self.owners,
            privileges: self.privileges,
            on_error: self.on_error.value(cx).unwrap_or_default(),
            disable_triggers: self.disable_triggers,
            jobs: jobs(&self.jobs, cx)?,
            programs: self.programs.read(cx).path(cx),
            ..Restore::new(file)
        };
        match job.problem() {
            Some(problem) => Err(problem.into()),
            None => Ok(job),
        }
    }

    /// What a whole copy takes the place of, unless nothing is there.
    fn warning(&self, cx: &App) -> Option<SharedString> {
        if !self.is_copy {
            return None;
        }
        let catalogs = State::global(cx).catalogs.read(cx);
        let catalog = catalogs.catalog(self.connection);
        let main = catalog.as_ref().and_then(|catalog| catalog.schema("main"));
        // Nobody may have looked yet.
        let is_empty = main.is_some_and(|main| main.loaded && main.relations.is_empty());
        let name = name_of(self.connection, cx);
        (!is_empty).then(|| {
            format!("Everything in {name} will be lost. Press Restore again if you want that.")
                .into()
        })
    }

    /// Whether the dialog can close.
    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        let missing = self.program.as_ref().is_some_and(Result::is_err);
        let job = match missing {
            true => Err("Without the program nothing can be restored.".into()),
            false => self.job(cx),
        };
        if job.is_ok()
            && !run::is_scheduled(cx)
            && !std::mem::replace(&mut self.is_warned, true)
            && let Some(warning) = self.warning(cx)
        {
            self.error = Some(warning);
            return false;
        }
        match job {
            Ok(job) => {
                let mut kept = KEPT.get(cx).unwrap_or_default();
                keep_folder(&mut kept, &self.terms, job.programs.as_ref());
                KEPT.set(Some(kept), cx);
                let connection = self.connection;
                let again = run::again(cx, open_restore, |form, problem, _, _| {
                    // It would replace everything, so it asks once more.
                    form.is_warned = false;
                    form.error = run::problem(problem);
                });
                cx.defer(move |cx| run::run("Restore", connection, Job::Restore(job), again, cx));
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    fn tick(
        &self,
        id: &'static str,
        label: &'static str,
        value: bool,
        change: fn(&mut Self, bool),
        cx: &mut Context<Self>,
    ) -> Div {
        parts::indented(ui::checkbox(id, label).checked(value).on_click(cx.listener(
            move |this, checked: &bool, _, cx| {
                change(this, *checked);
                this.error = None;
                cx.notify();
            },
        )))
    }
}

impl Render for RestoreForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let terms = self.terms;
        let left = v_flex()
            .child(parts::row("Backup", self.file.clone()))
            .when(
                !self.is_copy && !(terms.copies_file && !self.is_there),
                |left| {
                    left.child(parts::row(
                        "After an error",
                        self.on_error.field("After an error"),
                    ))
                },
            )
            .when(!self.is_sql && !terms.copies_file, |left| {
                left.child(parts::row("Content", self.content.field("Content")))
                    .child(parts::input("Jobs", &self.jobs))
                    .child(self.tick(
                        "clean",
                        "Remove what is there first",
                        self.clean,
                        |this, on| this.clean = on,
                        cx,
                    ))
                    .child(self.tick(
                        "owners",
                        "Who owns what",
                        self.owners,
                        |this, on| this.owners = on,
                        cx,
                    ))
                    .child(self.tick(
                        "privileges",
                        "Who may do what",
                        self.privileges,
                        |this, on| this.privileges = on,
                        cx,
                    ))
                    .child(self.tick(
                        "triggers",
                        "Keep triggers from running",
                        self.disable_triggers,
                        |this, on| this.disable_triggers = on,
                        cx,
                    ))
            })
            .when(
                (!self.is_sql || terms.runs_scripts) && !terms.copies_file,
                |left| {
                    left.child(parts::row(
                        format!("{} in", terms.restore),
                        self.programs.clone(),
                    ))
                },
            )
            .when(terms.runs_scripts, |left| {
                left.child(program_note(self.program.as_ref(), terms.restore, cx))
            })
            .when(!terms.takes_back, |left| {
                left.child(ui::note(
                    NoteKind::Info,
                    "New tables can't be taken back here, so what was restored before an error \
                     stays.",
                    cx,
                ))
            })
            .when(self.clean && !self.is_sql && !terms.copies_file, |left| {
                let name = name_of(self.connection, cx);
                let text = format!(
                    "What has the same names in {name} is removed first, and what is in it now \
                     is lost."
                );
                left.child(ui::note(NoteKind::Warning, text, cx))
            });
        let right = match (&self.archive, self.is_sql) {
            (Some(archive), _) if self.is_copy => {
                let tables = archive.items.iter().filter(|item| item.kind == "TABLE");
                parts::empty(
                    format!(
                        "This is a database with {}. It replaces everything that is in the \
                         database now.",
                        ui::count(tables.count(), "table", "tables")
                    ),
                    false,
                    cx,
                )
                .into_any_element()
            }
            (Some(_), _) => self.items.clone().into_any_element(),
            (None, true) if self.is_there => {
                parts::empty("This is an SQL script. It is run as a whole.", false, cx)
                    .into_any_element()
            }
            (None, _) => parts::empty(
                match terms.formats {
                    _ if terms.copies_file => {
                        "Choose a copy of a database, or an SQL script.".to_owned()
                    }
                    [BackupFormat::Sql] => format!(
                        "Choose a file that {} wrote, or any other SQL script.",
                        terms.dump
                    ),
                    _ => format!(
                        "Choose a file that {} wrote, or its folder. What is in it appears here.",
                        terms.dump
                    ),
                },
                self.reading.is_some(),
                cx,
            )
            .into_any_element(),
        };
        let right = v_flex()
            .when(self.archive.is_some() && !self.is_copy, |right| {
                let about = self.archive.as_ref().map_or(&[][..], |it| &it.about);
                let lines = about.iter().map(|(name, value)| format!("{name}: {value}"));
                let all = SharedString::from(lines.collect::<Vec<_>>().join("\n"));
                right.child(
                    h_flex()
                        .flex_shrink_0()
                        .gap(size(8.))
                        .child(parts::heading("Objects"))
                        .child(
                            parts::note(origin(about), cx)
                                .id("about")
                                .min_w_0()
                                .truncate()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(all.clone()).build(window, cx)
                                }),
                        ),
                )
            })
            .child(div().flex_1().min_h_0().child(right));
        parts::two_columns(370., left, right, self.error.clone(), window, cx)
    }
}

/// When a backup was made and by what, in a line. The rest is in its tooltip.
fn origin(about: &[(String, String)]) -> String {
    let find = |start: &str| {
        let mut about = about.iter();
        about.find_map(|(name, value)| name.starts_with(start).then_some(value.as_str()))
    };
    let first = |text: &'static str| find(text)?.split(' ').next();
    let date = first("Archive created at").and_then(|day| day.parse::<jiff::civil::Date>().ok());
    let date = date.map(|date| format!("From {}", date.strftime("%-d %B %Y")));
    let version = first("Dumped from database version");
    let version = version.map(|version| format!("PostgreSQL {version}"));
    let known: Vec<_> = date.into_iter().chain(version).collect();
    known.join(", ")
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use otterbase_core::{catalog::ObjectName, transfer::BackupFormat};
    use otterbase_store::Store;

    use super::{BackupForm, PathField, RestoreForm, terms};
    use crate::{
        features::transfer::run::{
            EntryState,
            testing::{execute, finish, outcome, start, start_on},
        },
        tests::TestApp,
    };

    #[test]
    fn says_in_a_line_where_a_backup_is_from() {
        let line = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let about = [
            line("Archive created at", "2026-12-24 10:00:00 CET"),
            line("dbname", "shop"),
            line("Dumped from database version", "18.1 (Debian 18.1-1)"),
        ];
        assert_eq!(
            super::origin(&about),
            "From 24 December 2026, PostgreSQL 18.1"
        );
        assert_eq!(super::origin(&about[1..2]), "");
    }

    fn choose(app: &mut TestApp, field: &Entity<PathField>, path: &std::path::Path) {
        app.update(|window, cx| {
            let input = field.read(cx).input().clone();
            input.update(cx, |input, cx| {
                input.replace_all(path.display().to_string(), window, cx);
            });
        });
    }

    #[gpui_kit::test]
    fn a_database_of_mysql_comes_back(cx: &mut TestAppContext) {
        a_database_comes_back("OTTERBASE_TEST_MYSQL_URL", 0, cx);
    }

    #[gpui_kit::test]
    fn a_database_of_mariadb_comes_back(cx: &mut TestAppContext) {
        a_database_comes_back("OTTERBASE_TEST_MARIADB_URL", 1, cx);
    }

    fn a_database_comes_back(server: &str, tools: usize, cx: &mut TestAppContext) {
        let Some(tools) = std::env::var_os("OTTERBASE_TEST_MYSQL_TOOLS")
            .and_then(|folders| std::env::split_paths(&folders).nth(tools))
        else {
            eprintln!("skipped: OTTERBASE_TEST_MYSQL_TOOLS is not set");
            return;
        };
        let folder = tempfile::tempdir().unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let sql = "create table $schema.t (id int); insert into $schema.t values (1), (2)";
        let Some((id, schema)) = start_on(server, &mut app, sql) else {
            return;
        };
        let path = folder.path().join("t.sql");
        let table = ObjectName::new(&schema, "t");
        let form = app.update(|window, cx| {
            let terms = terms(id, cx).unwrap();
            cx.new(|cx| BackupForm::new(id, terms, None, Some(table.clone()), window, cx))
        });
        app.update(|window, cx| {
            form.update(cx, |form, cx| {
                assert_eq!(form.format(cx), BackupFormat::Sql);
                let item = super::PickItem {
                    value: table,
                    name: "t".into(),
                    detail: "".into(),
                    icon: super::IconName::Table2,
                    picked: true,
                };
                form.tables
                    .update(cx, |list, cx| list.set_items(vec![item], cx));
                let _ = &window;
            });
        });
        let (target, programs) = app.update(|_, cx| {
            let form = form.read(cx);
            (form.target.clone(), form.programs.clone())
        });
        choose(&mut app, &programs, &tools);
        choose(&mut app, &target, &path);
        app.wait(|_, cx| matches!(form.read(cx).program, Some(Ok(_))));
        assert!(app.update(|_, cx| form.update(cx, BackupForm::submit)));
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");

        // The backup of a table goes into the database of the connection.
        execute(&mut app, id, "drop table if exists t");
        let form = app.update(|window, cx| {
            let terms = terms(id, cx).unwrap();
            cx.new(|cx| RestoreForm::new(id, terms, window, cx))
        });
        let file = app.update(|_, cx| form.read(cx).file.clone());
        choose(&mut app, &file, &path);
        app.wait(|_, cx| form.read(cx).is_there);
        assert!(app.update(|_, cx| form.update(cx, RestoreForm::submit)));
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");
        execute(&mut app, id, "drop table t");
        finish(&mut app, id, &schema);
    }

    /// Without programs that fit the server there is nothing to test.
    #[gpui_kit::test]
    fn a_schema_comes_back(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let mut app = TestApp::start(Store::in_memory(), cx);
        let sql = "create table $schema.t (id int); insert into $schema.t values (1), (2)";
        let Some((id, schema)) = start(&mut app, sql) else {
            return;
        };
        let path = folder.path().join("t.dump");
        let form = app.update(|window, cx| {
            cx.new(|cx| {
                BackupForm::new(
                    id,
                    terms(id, cx).unwrap(),
                    Some(schema.clone()),
                    None,
                    window,
                    cx,
                )
            })
        });
        app.wait(|_, cx| form.read(cx).program.is_some());
        if let Some(Err(missing)) = app.update(|_, cx| form.read(cx).program.clone()) {
            eprintln!("skipped: {missing}");
            return finish(&mut app, id, &schema);
        }
        // The tree hasn't read the schema, which was made behind its back.
        app.update(|window, cx| {
            form.update(cx, |form, cx| {
                let item = super::PickItem {
                    value: schema.clone(),
                    name: schema.clone().into(),
                    detail: "".into(),
                    icon: super::IconName::Layers,
                    picked: true,
                };
                form.schemas
                    .update(cx, |list, cx| list.set_items(vec![item], cx));
                let _ = &window;
            });
        });
        let target = app.update(|_, cx| form.read(cx).target.clone());
        choose(&mut app, &target, &path);
        assert!(app.update(|_, cx| form.update(cx, BackupForm::submit)));
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");

        execute(&mut app, id, &format!("drop schema {schema} cascade"));
        let form = app.update(|window, cx| {
            cx.new(|cx| RestoreForm::new(id, terms(id, cx).unwrap(), window, cx))
        });
        let file = app.update(|_, cx| form.read(cx).file.clone());
        choose(&mut app, &file, &path);
        app.wait(|_, cx| form.read(cx).archive.is_some());
        assert!(app.update(|_, cx| form.update(cx, RestoreForm::submit)));
        let done = outcome(&mut app);
        assert!(matches!(done, EntryState::Done(_)), "{done:?}");
        execute(&mut app, id, &format!("insert into {schema}.t values (3)"));
        finish(&mut app, id, &schema);
    }
}
