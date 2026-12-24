//! Comparing, syncing, and copying as work that can be saved.
//!
//! The connection that a job runs on is the one that it may change. The other
//! side is named by its number, never with a password; whoever runs the job
//! opens it and hands it over with [`Other::give`].

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Comparison, Copied, CopyPlan, CopyTables, Loaded, Migration, RowChoice, RowState, SchemaDiff,
    SchemaPair, Scratch, Snapshot, State, Sync, SyncOptions, TablePair, TableSync,
};
use crate::{
    Connection,
    catalog::{Catalog, ObjectKind, ObjectRef, Schemas},
    ddl::{ApplyError, ApplyEvent, Baseline, ChangeOptions, Options, Renames, Warning, apply},
    transfer::{
        Compression, Control, ErrorKind, IfExists, JobError, Output, Report, Target, open_input,
    },
};

/// The connection that a job only reads from.
#[derive(Clone, Serialize, Deserialize)]
pub struct Other {
    pub connection: Uuid,
    /// What it was called when the job was made.
    #[serde(default)]
    pub name: String,
    #[serde(skip)]
    opened: Option<Connection>,
}

impl Other {
    pub fn new(connection: Uuid, name: impl Into<String>) -> Self {
        Self {
            connection,
            name: name.into(),
            opened: None,
        }
    }

    pub fn give(&mut self, connection: Connection) {
        self.opened = Some(connection);
    }

    fn opened(&self) -> Result<&Connection, JobError> {
        self.opened.as_ref().ok_or_else(|| {
            JobError::new(
                ErrorKind::Connection,
                format!("“{}” isn't connected.", self.name),
            )
        })
    }
}

impl PartialEq for Other {
    fn eq(&self, other: &Self) -> bool {
        self.connection == other.connection && self.name == other.name
    }
}

impl fmt::Debug for Other {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Other({}, {:?})", self.connection, self.name)
    }
}

/// What was worked out for asking the user, so that exactly this runs.
struct Memo<T>(Arc<Mutex<Option<T>>>);

impl<T> Memo<T> {
    fn set(&self, value: T) {
        if let Ok(mut known) = self.0.lock() {
            *known = Some(value);
        }
    }

    fn take(&self) -> Option<T> {
        self.0.lock().ok()?.take()
    }
}

impl<T> Default for Memo<T> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<T> Clone for Memo<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> PartialEq for Memo<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<T> fmt::Debug for Memo<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Memo")
    }
}

/// What to do with the differences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Then {
    /// Says what they are.
    #[default]
    Report,
    /// Writes a script that makes them.
    Write { path: PathBuf, if_exists: IfExists },
    /// Makes them.
    Run,
}

/// How a database should be.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wanted {
    Connection(Other),
    /// A file that [`Snapshot::write`] wrote.
    Snapshot(PathBuf),
    /// A file with SQL, which is tried out in a database of its own.
    Script(PathBuf),
}

/// Compares schemas, and can change those of the job's own connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompareSchemas {
    pub wanted: Wanted,
    /// Which belong together. Empty for all with the same names.
    #[serde(default)]
    pub schemas: Vec<SchemaPair>,
    #[serde(default)]
    pub then: Then,
    /// Drops what only the job's own connection has.
    #[serde(default)]
    pub drops: bool,
    /// Goes on even if rows or values are lost.
    #[serde(default)]
    pub loses_data: bool,
    #[serde(skip)]
    ready: Memo<Ready>,
}

struct Ready {
    diff: SchemaDiff,
    /// `None` if nobody can write it for this database.
    migration: Option<Migration>,
    /// What would have to go, although the job drops nothing.
    in_the_way: Vec<ObjectRef>,
    now: Loaded,
    notes: Vec<String>,
}

impl Ready {
    fn check(&self) -> Result<(), JobError> {
        if self.in_the_way.is_empty() {
            return Ok(());
        }
        let names: Vec<_> = self.in_the_way.iter().map(called).collect();
        Err(JobError::new(
            ErrorKind::Refused,
            format!(
                "It can't be done without dropping what is only here: {}. This job doesn't drop \
                 anything, so nothing was changed.",
                names.join(", ")
            ),
        ))
    }
}

const INCLUDE: Options = Options {
    owners: false,
    privileges: false,
    comments: true,
};

impl CompareSchemas {
    pub fn new(wanted: Wanted) -> Self {
        Self {
            wanted,
            schemas: Vec::new(),
            then: Then::Report,
            drops: false,
            loses_data: false,
            ready: Memo::default(),
        }
    }

    fn scratch(
        &self,
        path: &Path,
        connection: &Connection,
        now: &Catalog,
        control: &Control,
    ) -> Result<Scratch, JobError> {
        let script = read_text(path)?;
        let known = Loaded::read(connection, Schemas::None, control)?;
        let names = self.schemas.iter().filter_map(|pair| pair.now.as_deref());
        let like = names
            .filter_map(|name| now.schema(name))
            .next()
            .map(|like| &**like);
        Scratch::new(&script, connection, &known.catalog, like)
    }

    fn now(&self, connection: &Connection, control: &Control) -> Result<Loaded, JobError> {
        Loaded::read(connection, self.names(|pair| &pair.now), control)
    }

    fn names(&self, side: impl Fn(&SchemaPair) -> &Option<String>) -> Schemas {
        match self.schemas.is_empty() {
            true => Schemas::User,
            false => Schemas::Named(
                self.schemas
                    .iter()
                    .filter_map(|p| side(p).clone())
                    .collect(),
            ),
        }
    }

    fn prepare(&self, connection: &Connection, control: &Control) -> Result<Ready, JobError> {
        let now = self.now(connection, control)?;
        let mut wanted = match &self.wanted {
            Wanted::Connection(other) => {
                Loaded::read(other.opened()?, self.names(|pair| &pair.wanted), control)?
            }
            Wanted::Snapshot(path) => Snapshot::read(path)?.loaded(),
            Wanted::Script(path) => {
                let scratch = self.scratch(path, connection, &now.catalog, control)?;
                scratch.run(connection, control)?
            }
        };
        if wanted.driver != now.driver {
            return Err(JobError::invalid(
                "These are different kinds of databases, so their definitions can't be compared.",
            ));
        }
        control.progress(|progress| progress.step = "Comparing".into());
        let mut pairs = match self.schemas.is_empty() {
            true => SchemaPair::by_name(&now.catalog, &wanted.catalog),
            false => self.schemas.clone(),
        };
        wanted
            .notes
            .extend(SchemaPair::keep_possible(&mut pairs, connection.dialect()));
        // Where a script can't choose the schema that it fills, that one is
        // called something else.
        if let (Wanted::Script(_), [only], [pair]) =
            (&self.wanted, &wanted.catalog.schemas[..], &mut pairs[..])
            && (connection.capabilities().schemas_are_databases
                || connection.driver().workbench().is_some())
        {
            pair.wanted = Some(only.name.clone());
        }
        for (loaded, side) in [(&now, 0), (&wanted, 1)] {
            for pair in &pairs {
                let name = if side == 0 { &pair.now } else { &pair.wanted };
                if let Some(name) = name
                    && loaded.catalog.schema(name).is_none()
                {
                    let place = if side == 0 {
                        "here"
                    } else {
                        "on the other side"
                    };
                    return Err(JobError::invalid(format!(
                        "There is no schema {name} {place}."
                    )));
                }
            }
        }
        let diff = SchemaDiff::new(
            &now.catalog,
            &wanted.catalog,
            &pairs,
            INCLUDE,
            Renames::default(),
            connection.dialect(),
            (&now.server(), &wanted.server()),
        );
        let is_chosen = |state: State| match state {
            State::Same => false,
            State::Extra => self.drops,
            State::Missing | State::Different => true,
        };
        let items = diff.items().iter().filter(|item| is_chosen(item.state));
        let chosen = diff.choose(&items.map(|item| item.object.clone()).collect::<Vec<_>>());
        // A routine that only takes other arguments is still the same one.
        let is_remade = |object: &ObjectRef| {
            let mut others = chosen.objects.iter();
            matches!(object.kind, ObjectKind::Routine(_))
                && others.any(|other| {
                    (other.kind, &other.name) == (object.kind, &object.name)
                        && diff.item(other).is_some_and(|i| i.state == State::Missing)
                })
        };
        let is_extra = |object: &&ObjectRef| {
            let item = diff.item(object);
            item.is_some_and(|item| item.state == State::Extra)
        };
        let in_the_way: Vec<_> = match self.drops {
            true => Vec::new(),
            false => {
                let objects = chosen.objects.iter().filter(is_extra);
                objects.filter(|o| !is_remade(o)).cloned().collect()
            }
        };
        let options = ChangeOptions {
            include: INCLUDE,
            major: connection.server().major,
            ..ChangeOptions::default()
        };
        let migration = diff.migrate(&chosen, &options);
        Ok(Ready {
            notes: std::mem::take(&mut wanted.notes),
            diff,
            migration,
            in_the_way,
            now,
        })
    }

    pub fn problem(&self) -> Option<String> {
        match (&self.wanted, &self.then) {
            (Wanted::Script(_), _) if self.schemas.len() > 1 => None,
            (_, Then::Write { path, .. }) if path.as_os_str().is_empty() => {
                Some("Choose a file.".into())
            }
            _ => None,
        }
    }

    /// What will run on the job's own connection.
    pub fn sql(&self, connection: &Connection, control: &Control) -> Result<String, JobError> {
        if let Wanted::Script(path) = &self.wanted
            && connection.driver().workbench().is_none()
        {
            // What differs shows only once the script was tried out.
            let now = self.now(connection, control)?;
            let mut sql = self
                .scratch(path, connection, &now.catalog, control)?
                .steady_sql();
            if self.then == Then::Run {
                let schemas = now.catalog.schemas.iter().filter(|schema| schema.loaded);
                for schema in schemas.filter(|schema| !schema.system) {
                    let name = connection.dialect().quote_identifier(&schema.name);
                    let changes = match self.drops || self.loses_data {
                        true => format!("drop schema {name} /* or parts of it */"),
                        false => format!("alter table {name}.any_table add any_column int"),
                    };
                    sql += &format!(";\n-- Then what differs in {name} is changed\n{changes}");
                }
            }
            return Ok(sql);
        }
        if self.then != Then::Run {
            return Ok(String::new());
        }
        let ready = self.prepare(connection, control)?;
        ready.check()?;
        let migration = ready.migration.as_ref();
        let sql = migration.map(|migration| migration.plan.to_string());
        self.ready.set(ready);
        Ok(sql.unwrap_or_default())
    }

    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Report, JobError> {
        let ready = match self.ready.take() {
            Some(ready) => ready,
            None => self.prepare(connection, control)?,
        };
        if self.then != Then::Report {
            ready.check()?;
        }
        let Ready {
            diff,
            migration,
            now,
            mut notes,
            ..
        } = ready;
        let different = diff.items().iter().filter(|item| item.state != State::Same);
        let extra = different.clone().filter(|item| item.state == State::Extra);
        let (different, extra) = (different.count(), extra.count());
        if self.then == Then::Report {
            for item in diff.items() {
                let own = item.notes.iter();
                notes.extend(own.map(|note| format!("{}: {note}", called(&item.object))));
                let what = match item.state {
                    State::Same => continue,
                    State::Missing => "is missing",
                    State::Extra => "is only here",
                    State::Different => "is different",
                };
                notes.push(format!("{} {what}.", called(&item.object)));
            }
        }
        for suggestion in diff.suggestions() {
            let to = match &suggestion.column {
                Some((from, to)) => format!("{from} of {} could be {to}", suggestion.to),
                None => format!("{} could be {}", called(&suggestion.object), suggestion.to),
            };
            notes.push(format!(
                "{to} under its old name, but counts as something else."
            ));
        }
        let mut report = Report {
            summary: match different {
                0 => "No differences".into(),
                1 => "1 difference".into(),
                count => format!("{count} differences"),
            },
            notes,
            ..Report::default()
        };
        if self.then == Then::Report || different == 0 {
            return Ok(report);
        }
        let migration = migration.ok_or_else(|| {
            JobError::invalid(
                "The two servers write definitions differently, so there is no script. They \
                 can only be compared.",
            )
        })?;
        if extra > 0 && !self.drops {
            let things = if extra == 1 {
                "object that is"
            } else {
                "objects that are"
            };
            report
                .notes
                .push(format!("{extra} {things} only here stay."));
        }
        let mut lost = Vec::new();
        for step in &migration.plan.steps {
            for warning in &step.warnings {
                match warning {
                    Warning::LosesData(_) => {
                        lost.push(format!("{}: {warning}", called(&step.step.object)))
                    }
                    _ => report
                        .notes
                        .push(format!("{}: {warning}", called(&step.step.object))),
                }
            }
        }
        if !lost.is_empty() && !self.loses_data && self.then == Then::Run {
            return Err(JobError::new(
                ErrorKind::Refused,
                format!(
                    "This would lose data, so nothing was changed.\n{}",
                    lost.join("\n")
                ),
            ));
        }
        report.notes.extend(lost);
        match &self.then {
            Then::Report => {}
            Then::Write { path, if_exists } => {
                let target = Target::File(path.clone());
                let mut output = Output::create(&target, *if_exists, Compression::of(path))?;
                output.write(format!("{}\n", migration.plan).as_bytes())?;
                output.commit()?;
                report.files.push(path.clone());
                report.summary += ", script written";
            }
            Then::Run => {
                let baseline = now.what.clone().map(|what| Baseline {
                    what,
                    catalog: now.catalog.clone(),
                });
                let steps = migration.plan.steps.len();
                change(connection, migration, baseline, control)?;
                let end = if steps == 1 { "" } else { "s" };
                report.summary += &format!(", {steps} statement{end} run");
            }
        }
        Ok(report)
    }
}

fn change(
    connection: &Connection,
    migration: Migration,
    baseline: Option<Baseline>,
    control: &Control,
) -> Result<(), JobError> {
    let steps = migration.plan.steps.iter();
    let names: Vec<String> = steps.map(|step| called(&step.step.object)).collect();
    let plan = migration.plan.clone();
    let running = apply(connection, migration.plan, baseline);
    let events = running.events();
    let result = loop {
        let event = match control.wait(events.recv()) {
            Ok(event) => event,
            Err(_) => {
                running.cancel();
                events.recv_blocking()
            }
        };
        match event {
            Ok(ApplyEvent::Step(at)) => control.progress(|progress| {
                progress.step = format!("Changing {}", names[at]);
                progress.thousandths = Some((at * 1000 / names.len().max(1)) as u16);
            }),
            Ok(ApplyEvent::Done(result)) => break result,
            Err(_) => return Err(JobError::cancelled()),
        }
    };
    let Err(error) = result else { return Ok(()) };
    let mut restored = String::new();
    let (applied, step, uncertain) = match &error {
        ApplyError::Connect(error) => {
            return Err(JobError::new(ErrorKind::Connection, error.to_string()));
        }
        ApplyError::Changed(_) => (0, None, false),
        ApplyError::Failed {
            applied,
            step,
            uncertain,
            restored: way_back,
            ..
        } => {
            let rescue = step.and_then(|step| plan.steps.get(step)?.rescue.as_ref());
            match (way_back, rescue) {
                (Some(Ok(())), _) => restored = "\nWhat had to go for it was put back.".into(),
                (Some(Err(error)), Some(rescue)) => {
                    restored = format!(
                        "\nWhat had to go for it couldn't be put back: {error}\nRun this to \
                         make it again:\n{}",
                        rescue.sql.join(";\n")
                    );
                }
                _ => {}
            }
            (plan.count(*applied), *step, *uncertain)
        }
    };
    let what = step.map_or(String::new(), |step| format!("{}: ", names[step]));
    let how_far = match applied {
        _ if uncertain => "The connection broke, so look at what was changed.".into(),
        0 => "Nothing was changed.".to_owned(),
        1 => "The first change is final.".into(),
        count => format!("The first {count} changes are final."),
    };
    let kind = match control.is_cancelled() && applied == 0 {
        true => ErrorKind::Cancelled,
        false => ErrorKind::Database,
    };
    Err(JobError::new(
        kind,
        format!("{what}{error}{restored}\n{how_far}"),
    ))
}

/// An object as people read it.
fn called(object: &ObjectRef) -> String {
    match (object.kind, &object.detail) {
        (ObjectKind::Schema, _) => format!("Schema {}", object.name.schema),
        (ObjectKind::Routine(_), Some(arguments)) => format!("{}({arguments})", object.name),
        (_, Some(part)) => format!("{} of {}", part, object.name),
        _ => object.name.to_string(),
    }
}

fn read_text(path: &Path) -> Result<String, JobError> {
    use std::io::Read as _;
    let mut text = String::new();
    open_input(path)?
        .reader
        .read_to_string(&mut text)
        .map_err(|error| JobError::file(path, "read", &error))?;
    Ok(text)
}

/// Compares the rows of tables, and can change those of the job's own
/// connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncRows {
    pub from: Other,
    pub tables: Vec<TablePair>,
    #[serde(default)]
    pub choice: RowChoice,
    #[serde(default)]
    pub options: SyncOptions,
    #[serde(default)]
    pub then: Then,
}

impl SyncRows {
    pub fn problem(&self) -> Option<String> {
        let choice = &self.choice;
        match () {
            () if self.tables.is_empty() => Some("Choose at least one table.".into()),
            () if self.then != Then::Report
                && !(choice.insert || choice.update || choice.delete) =>
            {
                Some("Choose what to change: add, change, or delete rows.".into())
            }
            () => None,
        }
    }

    pub fn sql(&self, connection: &Connection, control: &Control) -> Result<String, JobError> {
        if self.then != Then::Run {
            return Ok(String::new());
        }
        let comparison = Comparison::new(connection, self.from.opened()?);
        let mut pairs = Vec::new();
        for pair in &self.tables {
            pairs.push(comparison.resolve(pair, control)?);
        }
        let sql = Sync::templates(pairs, &self.choice, &self.options, connection.dialect())?;
        Ok(sql.join(";\n"))
    }

    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Report, JobError> {
        let mut comparison = Comparison::new(connection, self.from.opened()?);
        let mut tables = Vec::new();
        let mut report = Report::default();
        let mut different = 0;
        for pair in &self.tables {
            let diff = comparison.compare(pair, control)?;
            let count = |state| diff.rows.count(Some(state));
            different += diff.rows.count(None);
            if !diff.is_same() {
                report.notes.push(format!(
                    "{}: {} missing, {} different, {} only here",
                    pair.now,
                    count(RowState::Missing),
                    count(RowState::Different),
                    count(RowState::Extra)
                ));
            }
            let notes = diff.notes().into_iter();
            report
                .notes
                .extend(notes.map(|note| format!("{}: {note}", pair.now)));
            tables.push(TableSync {
                diff,
                choice: self.choice.clone(),
            });
        }
        // Their transactions would only be in the way.
        drop(comparison);
        report.summary = match different {
            0 => "No differences".into(),
            1 => "1 row differs".into(),
            count => format!("{count} rows differ"),
        };
        let sync = Sync {
            tables,
            options: self.options.clone(),
        };
        match &self.then {
            Then::Report => {}
            Then::Write { path, if_exists } => {
                sync.export(connection, path, *if_exists, control)?;
                report.files.push(path.clone());
                report.summary += ", script written";
            }
            Then::Run => {
                let done = sync.run(connection, control)?;
                report.notes.extend(done.notes);
                report.summary += &format!(
                    ", {} added, {} changed, {} deleted",
                    done.inserted, done.updated, done.deleted
                );
            }
        }
        Ok(report)
    }
}

/// Copies tables to the job's own connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Copy {
    pub from: Other,
    #[serde(flatten)]
    pub copy: CopyTables,
    #[serde(skip)]
    ready: Memo<CopyPlan>,
}

impl Copy {
    pub fn new(from: Other, copy: CopyTables) -> Self {
        Self {
            from,
            copy,
            ready: Memo::default(),
        }
    }

    pub fn plan(&self, connection: &Connection, control: &Control) -> Result<CopyPlan, JobError> {
        self.copy.plan(self.from.opened()?, connection, control)
    }

    pub fn sql(&self, connection: &Connection, control: &Control) -> Result<String, JobError> {
        let plan = self.plan(connection, control)?;
        let sql = plan.statements(connection.dialect()).join(";\n");
        self.ready.set(plan);
        Ok(sql)
    }

    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Report, JobError> {
        let plan = match self.ready.take() {
            Some(plan) => plan,
            None => self.plan(connection, control)?,
        };
        let done = plan.run(self.from.opened()?, connection, control)?;
        Ok(done.report(&plan))
    }
}

impl Copied {
    /// What to tell the user, with everything that wasn't carried over.
    pub fn report(self, plan: &CopyPlan) -> Report {
        let mut notes = Vec::new();
        for table in &plan.tables {
            let own = table.notes.iter();
            notes.extend(own.map(|note| format!("{}: {note}", table.to)));
        }
        notes.extend(self.notes);
        notes.extend(self.examples);
        let end = if self.rows == 1 { "" } else { "s" };
        let mut summary = format!("{} row{end} copied", self.rows);
        if self.bad > 0 {
            summary += &format!(", {} left out", self.bad);
        }
        Report {
            summary,
            notes,
            is_partial: self.bad > 0,
            files: Vec::new(),
        }
    }
}

/// Saves the definitions of a database to a file, for comparing them later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeSnapshot {
    pub path: PathBuf,
    #[serde(default)]
    pub if_exists: IfExists,
    /// Empty for all.
    #[serde(default)]
    pub schemas: Vec<String>,
}

impl TakeSnapshot {
    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Report, JobError> {
        let schemas = match self.schemas.is_empty() {
            true => Schemas::User,
            false => Schemas::Named(self.schemas.clone()),
        };
        let loaded = Loaded::read(connection, schemas, control)?;
        let missing = self
            .schemas
            .iter()
            .find(|name| loaded.catalog.schema(name).is_none());
        if let Some(name) = missing {
            return Err(JobError::invalid(format!("There is no schema {name}.")));
        }
        let params = &connection.profile().params;
        let snapshot = match params.is_file() {
            // Without the folders that it is in.
            true => Snapshot::new(&loaded, &params.label()),
            false => Snapshot::new(&loaded, &params.database),
        };
        snapshot.write(&self.path, self.if_exists)?;
        let count = snapshot.catalog.schemas.len();
        let end = if count == 1 { "" } else { "s" };
        Ok(Report {
            summary: format!("{count} schema{end} saved"),
            files: vec![self.path.clone()],
            ..Report::default()
        })
    }
}
