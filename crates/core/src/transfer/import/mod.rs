//! Reads rows from a file into a table.

mod guess;
pub(crate) mod load;
mod value;

use std::{ops::ControlFlow, path::PathBuf};

use serde::{Deserialize, Serialize};

pub use guess::{FileColumn, Guess, guess, tidy_name};
use load::{Conflict, Loader, Place, Refused, Rows};
pub use value::{DateOrder, ValueOptions, Wanted, convert};

use super::{
    Compression, Control, ErrorKind, IfExists, JobError, Output, Running, Target,
    read::{CellKind, InputFormat, Item, Record, read_counted},
    text::CsvOptions,
};
use crate::{
    Cell, Connection, Dialect, Session, Storage, TypeCategory,
    catalog::{ConstraintKind, Generated, ObjectName},
    data::TableDetails,
    dialect::OnConflict,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    pub file: PathBuf,
    pub format: InputFormat,
    #[serde(default)]
    pub values: ValueOptions,
    pub table: ObjectName,
    /// Creates the table first.
    #[serde(default)]
    pub create: Option<NewTable>,
    pub columns: Vec<Mapping>,
    #[serde(default)]
    pub mode: ImportMode,
    /// Empties the table first.
    #[serde(default)]
    pub truncate: bool,
    #[serde(default)]
    pub commit: Commit,
    #[serde(default)]
    pub on_error: OnError,
}

/// Which column of the file goes where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mapping {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTable {
    pub columns: Vec<NewColumn>,
    #[serde(default)]
    pub primary_key: Vec<String>,
    /// Takes a table with this name as it is, for imports that run again.
    #[serde(default)]
    pub if_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewColumn {
    pub name: String,
    /// As in SQL.
    pub type_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportMode {
    /// A row that is there already is an error.
    #[default]
    Insert,
    /// Rows that are there already stay as they are.
    Skip,
    /// Rows with the same values in these columns are changed.
    Update { key: Vec<String> },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Commit {
    /// Everything or nothing.
    #[default]
    AtEnd,
    /// After each part, so what was read stays even if a later part fails.
    EachBatch,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnError {
    #[default]
    Stop,
    /// Leaves out rows that don't fit.
    Skip {
        /// Gives up after so many.
        #[serde(default)]
        limit: Option<u64>,
        /// A CSV file that gets them, with their line and what is wrong.
        #[serde(default)]
        rejects: Option<PathBuf>,
    },
}

/// A row that wasn't imported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadRow {
    pub line: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Imported {
    /// Rows in the file.
    pub read: u64,
    /// Rows added or changed.
    pub written: u64,
    /// Rows that were there already and stayed.
    pub skipped: u64,
    pub bad: u64,
    /// The first bad rows.
    pub examples: Vec<BadRow>,
    pub notes: Vec<String>,
}

const MAX_EXAMPLES: usize = 100;

impl NewTable {
    fn create(&self, table: &ObjectName, dialect: &dyn Dialect) -> String {
        let quote = |name: &String| dialect.quote_identifier(name);
        let columns = self.columns.iter();
        let mut parts: Vec<_> = columns
            .map(|column| format!("{} {}", quote(&column.name), column.type_name))
            .collect();
        if !self.primary_key.is_empty() {
            let key: Vec<_> = self.primary_key.iter().map(quote).collect();
            parts.push(format!("primary key ({})", key.join(", ")));
        }
        let name = dialect.qualified_name(&table.schema, &table.name);
        let condition = if self.if_missing {
            "if not exists "
        } else {
            ""
        };
        format!(
            "create table {condition}{name} (\n    {}\n)",
            parts.join(",\n    ")
        )
    }
}

/// Finds the column for each one of the file, by names that are the same
/// except for case, spaces, and underscores.
pub fn match_columns(from: &[String], to: &[String]) -> Vec<Option<String>> {
    let plain = |name: &str| -> String {
        let chars = name.chars().filter(|c| c.is_alphanumeric());
        chars.flat_map(char::to_lowercase).collect()
    };
    let mut free: Vec<&String> = to.iter().collect();
    let mut take = |fits: &dyn Fn(&String) -> bool| {
        let at = free.iter().position(|name| fits(name))?;
        Some(free.remove(at).clone())
    };
    let mut found: Vec<_> = from.iter().map(|name| take(&|to| to == name)).collect();
    for (name, found) in from.iter().zip(&mut found) {
        let wanted = plain(name);
        if found.is_none() && !wanted.is_empty() {
            *found = take(&|to| plain(to) == wanted);
        }
    }
    found
}

/// Reads objects as a whole if the table has a JSON column of that name, and
/// says whether this changed the columns of the file.
pub fn keep_json(format: &mut InputFormat, columns: &[String], details: &TableDetails) -> bool {
    let InputFormat::Json(json) = format else {
        return false;
    };
    let is_whole = |name: &String| {
        let outer = name.split_once('.').map(|(outer, _)| outer.to_owned());
        let Some(outer) = outer else { return false };
        details.relation.columns.iter().any(|column| {
            column.category == TypeCategory::Json
                && match_columns(
                    std::slice::from_ref(&outer),
                    std::slice::from_ref(&column.name),
                ) != [None]
        })
    };
    let changes = json.flatten && columns.iter().any(is_whole);
    json.flatten &= !changes;
    changes
}

impl Import {
    /// What is wrong with the job itself.
    pub fn problem(&self, dialect: &dyn Dialect) -> Option<String> {
        if self.table.name.is_empty() {
            return Some("Choose a table.".into());
        }
        if self.columns.is_empty() {
            return Some("Choose a column of the table for at least one of the file.".into());
        }
        for (ix, column) in self.columns.iter().enumerate() {
            if self.columns[..ix].iter().any(|other| other.to == column.to) {
                return Some(format!("“{}” gets two columns of the file.", column.to));
            }
        }
        if let ImportMode::Update { key } = &self.mode {
            if key.is_empty() {
                return Some("Choose the columns by which rows are found.".into());
            }
            let has_values = |name: &&String| self.columns.iter().any(|c| c.to == **name);
            if let Some(name) = key.iter().find(|name| !has_values(name)) {
                return Some(format!("“{name}” finds the row, so it needs values."));
            }
        }
        if let Some(new) = &self.create {
            if new.columns.iter().any(|c| c.type_name.trim().is_empty()) {
                return Some("Every new column needs a type.".into());
            }
            // The types are SQL, which must not hold a statement of its own.
            if dialect.split(&new.create(&self.table, dialect)).len() != 1 {
                return Some("One of the types isn't valid.".into());
            }
        }
        None
    }

    /// The statements that change something, for asking whether they may run.
    pub fn statements(&self, dialect: &dyn Dialect) -> Vec<String> {
        let table = dialect.qualified_name(&self.table.schema, &self.table.name);
        let quote = |name: &String| dialect.quote_identifier(name);
        let names: Vec<_> = self
            .columns
            .iter()
            .map(|column| quote(&column.to))
            .collect();
        let mut statements = Vec::new();
        if let Some(new) = &self.create {
            statements.push(new.create(&self.table, dialect));
        }
        if self.truncate {
            statements.push(clear(dialect, &table, self.commit));
        }
        // What runs is a faster form of the same.
        let insert = format!("insert into {table} ({}) values (…)", names.join(", "));
        let key: Vec<_> = match &self.mode {
            ImportMode::Update { key } => key.iter().map(quote).collect(),
            _ => Vec::new(),
        };
        let on_conflict = match &self.mode {
            ImportMode::Insert => OnConflict::Fail,
            ImportMode::Skip => OnConflict::Skip,
            ImportMode::Update { .. } => OnConflict::Update(&key),
        };
        if let Some(ending) = dialect.insert_ending(&on_conflict, &names) {
            statements.push(insert + &ending);
            return statements;
        }
        statements.push(match &self.mode {
            ImportMode::Insert => insert,
            ImportMode::Skip => format!("{insert} on conflict do nothing"),
            ImportMode::Update { .. } => {
                format!("{insert} on conflict ({}) do update set …", key.join(", "))
            }
        });
        statements
    }

    pub fn start(self, connection: Connection) -> Running<Imported> {
        Running::start(move |control| self.run(&connection, control))
    }

    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Imported, JobError> {
        let dialect = connection.dialect();
        if let Some(problem) = self.problem(dialect) {
            return Err(JobError::invalid(problem));
        }
        // Without a file there is no reason to touch the table.
        super::open_input(&self.file)?;
        let mut rejects = Rejects::create(self)?;
        let session = open(connection, control)?;
        control.progress(|progress| progress.step = self.table.to_string());
        let run = |sql: &str| -> Result<(), JobError> {
            control.wait(session.fetch(sql))??;
            Ok(())
        };
        if let Some(sql) = dialect.prepare_loading() {
            run(sql)?;
        }
        // Where a new table can't be taken back, creating it ends whatever has
        // begun before.
        let takes_back = connection.capabilities().transactional_ddl;
        if takes_back {
            run(dialect.begin_writing())?;
        }
        if let Some(new) = &self.create {
            run(&new.create(&self.table, dialect))?;
        }
        let stays = match &self.create {
            Some(_) if !takes_back => format!("\nThe new table {} is there already.", self.table),
            _ => String::new(),
        };
        self.fill(connection, control, &session, rejects.as_mut(), takes_back)
            .map_err(|error| JobError {
                message: error.message + &stays,
                ..error
            })
            .and_then(|mut imported| {
                if let Some(rejects) = rejects {
                    imported.notes.extend(rejects.finish()?);
                }
                Ok(imported)
            })
    }

    fn fill(
        &self,
        connection: &Connection,
        control: &Control,
        session: &Session,
        rejects: Option<&mut Rejects>,
        has_begun: bool,
    ) -> Result<Imported, JobError> {
        let dialect = connection.dialect();
        let run = |sql: &str| -> Result<(), JobError> {
            control.wait(session.fetch(sql))??;
            Ok(())
        };
        if !has_begun {
            run(dialect.begin_writing())?;
        }
        if self.truncate {
            let table = dialect.qualified_name(&self.table.schema, &self.table.name);
            run(&clear(dialect, &table, self.commit))?;
        }
        let (types, place) = self.place(connection, session, control)?;
        let in_one = self.commit == Commit::AtEnd;
        if !in_one {
            run("commit")?;
        }
        let mut loader = Loader::new(session, control, place, !in_one)?;
        let mut state = State {
            job: self,
            dialect,
            imported: Imported::default(),
            rejects,
            places: Vec::new(),
            control,
        };
        if let Err(error) = self.read(&types, &mut loader, &mut state) {
            let message = match loader.committed() {
                0 => error.message,
                kept => format!("{}\n{kept} rows are saved already.", error.message),
            };
            return Err(JobError { message, ..error });
        }
        if in_one {
            run("commit")?;
        }
        Ok(state.imported)
    }

    fn read(
        &self,
        types: &[Wanted],
        loader: &mut Loader,
        state: &mut State,
    ) -> Result<(), JobError> {
        let mut rows = Rows::new(self.columns.len());
        // For the file with rows that don't fit.
        let mut originals: Vec<Record> = Vec::new();
        let control = state.control;
        let mut tell = |thousandths| control.progress(|p| p.thousandths = Some(thousandths));
        let report = read_counted(&self.file, &self.format, &mut tell, &mut |item| {
            match item {
                Item::Columns(names) => state.columns(names)?,
                Item::Bad { line, reason } => {
                    state.imported.read += 1;
                    if self.on_error == OnError::Stop {
                        // The server may refuse one before it.
                        state.load(loader, &mut rows, &originals)?;
                    }
                    state.bad(line, reason.to_owned(), None)?;
                }
                Item::Row(record) => {
                    state.imported.read += 1;
                    match self.convert(record, state, types, &mut rows) {
                        Ok(()) if state.rejects.is_some() => originals.push(record.clone()),
                        Ok(()) => {}
                        Err(reason) => {
                            if self.on_error == OnError::Stop {
                                state.load(loader, &mut rows, &originals)?;
                            }
                            state.bad(record.line, reason, Some(record))?;
                        }
                    }
                    if rows.is_full() {
                        state.load(loader, &mut rows, &originals)?;
                        originals.clear();
                    }
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;
        state.load(loader, &mut rows, &originals)?;
        for (name, count) in report.unknown_fields {
            state.imported.notes.push(format!(
                "“{name}” is missing in the first rows, so {count} of its values were left out."
            ));
        }
        control.check()
    }

    /// Looks up the table. This uses the job's own session, because others
    /// don't see a new table yet.
    fn place(
        &self,
        connection: &Connection,
        session: &Session,
        control: &Control,
    ) -> Result<(Vec<Wanted>, Place), JobError> {
        let details = describe(connection, session, &self.table, control)?;
        let mut types = Vec::new();
        let mut overrides_identity = false;
        for Mapping { to, .. } in &self.columns {
            let Some(column) = details.relation.column(to) else {
                let message = format!("{} has no column “{to}”.", self.table);
                return Err(JobError::invalid(message));
            };
            match column.generated {
                Generated::Stored(_) | Generated::Virtual(_) => {
                    return Err(JobError::invalid(format!(
                        "The database computes “{to}” by itself, so it can't be imported."
                    )));
                }
                Generated::IdentityAlways => overrides_identity = true,
                _ => {}
            }
            types.push(Wanted {
                type_name: column.type_name.clone(),
                category: column.category,
                from_json: matches!(self.format, InputFormat::Json(_)),
                dynamic: connection.dialect().has_dynamic_types(),
            });
        }
        let mut is_ambiguous = false;
        if let ImportMode::Update { key } = &self.mode
            && connection
                .dialect()
                .insert_ending(&OnConflict::Skip, std::slice::from_ref(&self.table.name))
                .is_some()
        {
            is_ambiguous =
                self.is_ambiguous(key, &details)? && !connection.dialect().finds_by_given_key();
        }
        let place = Place {
            table: self.table.clone(),
            columns: self.columns.iter().map(|c| c.to.clone()).collect(),
            types: types
                .iter()
                .map(|wanted| wanted.type_name.clone())
                .collect(),
            on_conflict: match &self.mode {
                ImportMode::Insert => Conflict::Fail,
                ImportMode::Skip => Conflict::Skip,
                ImportMode::Update { key } => Conflict::Update(key.clone()),
            },
            overrides_identity,
            needs_insert: details.relation.row_security,
            is_final: details.is_final,
            is_ambiguous,
        };
        Ok((types, place))
    }

    /// Whether a row could be taken for one with the same values in another
    /// unique key than the one it is to be found by.
    fn is_ambiguous(&self, wanted: &[String], details: &TableDetails) -> Result<bool, JobError> {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let is_wanted = |key: &Vec<Option<String>>| {
            let mut names = key.iter().flatten();
            key.len() == wanted.len() && names.all(|name| wanted.iter().any(|w| same(w, name)))
        };
        let keys = details.relation.indexes.iter().filter(|index| index.unique);
        let mut keys: Vec<_> = keys.map(|index| index.columns.clone()).collect();
        let constraints = details.relation.constraints.iter();
        let constraints = constraints
            .filter(|it| matches!(it.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique));
        keys.extend(constraints.map(|it| it.columns.iter().cloned().map(Some).collect()));
        if !keys.iter().any(is_wanted) {
            return Err(JobError::invalid(format!(
                "Rows can only be found by the primary key or a unique index, and {} has none \
                 of just {}.",
                self.table,
                wanted.join(", ")
            )));
        }
        // The server fills in a new number, which is never there yet.
        let is_new = |name: &str| {
            let column = details.relation.column(name);
            let is_numbered = column.is_some_and(|column| {
                matches!(
                    column.generated,
                    Generated::IdentityAlways | Generated::IdentityByDefault
                )
            });
            is_numbered && !self.columns.iter().any(|mapping| same(&mapping.to, name))
        };
        let is_other = |key: &Vec<Option<String>>| {
            !is_wanted(key) && !key.iter().flatten().any(|name| is_new(name))
        };
        Ok(keys.iter().any(is_other))
    }

    /// Adds a row, or says what is wrong with it.
    fn convert(
        &self,
        record: &Record,
        state: &State,
        types: &[Wanted],
        rows: &mut Rows,
    ) -> Result<(), String> {
        for ((place, wanted), column) in state.places.iter().zip(types).zip(&self.columns) {
            let (text, kind) = record.get(*place);
            let value = convert(text, kind, wanted, &self.values);
            let value = value.and_then(|value| {
                let lost = value
                    .as_deref()
                    .and_then(|value| state.dialect.loses(&wanted.type_name, value));
                lost.map_or(Ok(value), |lost| Err(lost.to_owned()))
            });
            match value {
                Ok(value) => {
                    // These formats tell the text “5” from the number.
                    let is_text = wanted.dynamic
                        && kind == CellKind::Quoted
                        && wanted.category != TypeCategory::Binary
                        && matches!(self.format, InputFormat::Json(_) | InputFormat::Excel(_));
                    rows.stored_cell(Cell {
                        text: value.as_deref(),
                        storage: is_text.then_some(Storage::Text),
                    });
                }
                Err(problem) => {
                    rows.discard_row();
                    let short: String = text.chars().take(80).collect();
                    let dots = if short.len() < text.len() { "…" } else { "" };
                    return Err(format!("{}: “{short}{dots}” {problem}.", column.to));
                }
            }
        }
        rows.end_row(record.line);
        Ok(())
    }
}

/// The statement that empties the table, in a way that can be taken back if
/// that is what the user wants.
pub(super) fn clear(dialect: &dyn Dialect, table: &str, commit: Commit) -> String {
    match commit {
        Commit::AtEnd => dialect.clear_table(table),
        Commit::EachBatch => dialect.truncate_table(table),
    }
}

pub(super) fn open(connection: &Connection, control: &Control) -> Result<Session, JobError> {
    let session = control.wait(connection.open_session().recv())?;
    let closed = |_| JobError::new(ErrorKind::Connection, "The connection was closed.");
    Ok(session.map_err(closed)??)
}

pub(super) fn describe(
    connection: &Connection,
    session: &Session,
    table: &ObjectName,
    control: &Control,
) -> Result<TableDetails, JobError> {
    let details = control.wait(connection.driver().describe_table(session, table))??;
    details.ok_or_else(|| JobError::invalid(format!("There is no table {table}.")))
}

/// What changes while the file is read.
struct State<'a> {
    job: &'a Import,
    dialect: &'static dyn Dialect,
    imported: Imported,
    rejects: Option<&'a mut Rejects>,
    /// The column of the file for each one of the table.
    places: Vec<usize>,
    control: &'a Control,
}

impl State<'_> {
    fn columns(&mut self, names: &[String]) -> Result<(), JobError> {
        for Mapping { from, .. } in &self.job.columns {
            let Some(place) = names.iter().position(|name| name == from) else {
                let message = format!("The file has no column “{from}”.");
                return Err(JobError::invalid(message));
            };
            self.places.push(place);
        }
        match &mut self.rejects {
            Some(rejects) => rejects.header(names),
            None => Ok(()),
        }
    }

    fn load(
        &mut self,
        loader: &mut Loader,
        rows: &mut Rows,
        originals: &[Record],
    ) -> Result<(), JobError> {
        loader.load(rows, &mut |Refused { row, line, error }| {
            self.bad(line, error, originals.get(row))
        })?;
        self.imported.written = loader.written();
        self.imported.skipped = loader.skipped();
        let read = self.imported.read;
        self.control.progress(|progress| progress.rows = read);
        Ok(())
    }

    fn bad(&mut self, line: u64, reason: String, row: Option<&Record>) -> Result<(), JobError> {
        let place = match self.job.format {
            InputFormat::Excel(_) => "Row",
            _ => "Line",
        };
        let OnError::Skip { limit, .. } = &self.job.on_error else {
            return Err(JobError::data(format!("{place} {line}: {reason}")));
        };
        self.imported.bad += 1;
        if let Some(rejects) = &mut self.rejects {
            rejects.row(line, &reason, row)?;
        }
        if let Some(limit) = limit
            && self.imported.bad > *limit
        {
            return Err(JobError::data(format!(
                "More than {limit} rows don't fit. The last one: {place} {line}: {reason}"
            )));
        }
        if self.imported.examples.len() < MAX_EXAMPLES {
            self.imported.examples.push(BadRow { line, reason });
        }
        Ok(())
    }
}

/// The file with rows that weren't imported.
struct Rejects {
    path: PathBuf,
    output: Output,
    count: u64,
}

impl Rejects {
    fn create(job: &Import) -> Result<Option<Self>, JobError> {
        let OnError::Skip {
            rejects: Some(path),
            ..
        } = &job.on_error
        else {
            return Ok(None);
        };
        let target = Target::File(path.clone());
        Ok(Some(Self {
            output: Output::create(&target, IfExists::Replace, Compression::of(path))?,
            path: path.clone(),
            count: 0,
        }))
    }

    fn write(&mut self, cells: &[Option<&str>]) -> Result<(), JobError> {
        let mut line = String::new();
        CsvOptions::default().row(&mut line, cells);
        self.output.write(line.as_bytes())
    }

    fn header(&mut self, names: &[String]) -> Result<(), JobError> {
        let mut cells = vec![Some("line"), Some("problem")];
        cells.extend(names.iter().map(|name| Some(name.as_str())));
        self.write(&cells)
    }

    fn row(&mut self, line: u64, reason: &str, row: Option<&Record>) -> Result<(), JobError> {
        self.count += 1;
        let line = line.to_string();
        let mut cells = vec![Some(line.as_str()), Some(reason)];
        let values = row.into_iter().flat_map(Record::iter);
        cells.extend(values.map(|(text, kind)| (kind != CellKind::Missing).then_some(text)));
        self.write(&cells)
    }

    /// Without bad rows, there is no file.
    fn finish(self) -> Result<Option<String>, JobError> {
        if self.count == 0 {
            return Ok(None);
        }
        self.output.commit()?;
        let path = self.path.display();
        Ok(Some(format!("Rows that don't fit are in {path}.")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_find_each_other() {
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let found = match_columns(
            &names(&["First Name", "id", "ID", "other", "%"]),
            &names(&["ID", "id", "first_name", "note"]),
        );
        let wanted = [Some("first_name"), Some("id"), Some("ID"), None, None];
        assert_eq!(found, wanted.map(|name| name.map(str::to_owned)));
    }
}
