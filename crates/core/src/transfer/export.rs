use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use super::text::CsvOptions;
use super::{
    Compression, Control, JobError, Output, Running,
    define::{Definitions, definitions},
    file::{Finished, copy_scratch, scratch},
    xlsx::{MAX_ROWS, Sheet, Workbook},
};
use crate::{
    Cell, Connection, Dialect, Origin, Query, QueryEvent, Request, RowBatch, Session,
    catalog::{Generated, ObjectName},
    data::{
        Filter, Format, OutputColumn, RowWriter, Sort, SqlTarget, TableColumn, TableDetails,
        TableQuery,
    },
    ddl::Script,
    dialect::Isolation,
};

/// Writes rows to files. Nothing gets its final name before all of it is
/// complete, so whatever goes wrong, no half file is left and no old one lost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Export {
    pub sources: Vec<Source>,
    pub format: ExportFormat,
    #[serde(default)]
    pub compression: Compression,
    pub target: Target,
    #[serde(default)]
    pub if_exists: IfExists,
}

/// Where rows come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Table {
        table: ObjectName,
        /// In this order. Empty for all.
        #[serde(default)]
        columns: Vec<String>,
        #[serde(default)]
        filter: Filter,
        /// The first counts most.
        #[serde(default)]
        sort: Vec<Sort>,
    },
    /// Whatever returns one result.
    Query {
        sql: String,
        /// For the sheet or file.
        name: String,
        /// The table to write into `INSERT` statements.
        #[serde(default)]
        table: Option<ObjectName>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// A file, or a folder if there are several sources and the format has
    /// room for only one.
    File(PathBuf),
    Stdout,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IfExists {
    #[default]
    Fail,
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Csv(CsvOptions),
    Json(JsonOptions),
    /// `INSERT` statements.
    Sql(InsertOptions),
    Excel(ExcelOptions),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JsonOptions {
    pub shape: JsonShape,
    /// Arrays instead of objects, without the names of the columns.
    pub without_names: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JsonShape {
    #[default]
    Array,
    /// One value for each line.
    Lines,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InsertOptions {
    pub rows_per_statement: usize,
    /// All in one transaction, so that running it adds everything or nothing.
    pub transaction: bool,
    /// Also creates the tables, with all that belongs to them.
    pub definitions: bool,
}

impl Default for InsertOptions {
    fn default() -> Self {
        Self {
            rows_per_statement: 100,
            transaction: true,
            definitions: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExcelOptions {
    pub header: bool,
    /// Dates as Excel's own, which can be sorted and calculated with. Those it
    /// can't hold exactly stay text.
    pub dates: bool,
}

impl Default for ExcelOptions {
    fn default() -> Self {
        Self {
            header: true,
            dates: true,
        }
    }
}

impl ExportFormat {
    /// With the dot.
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Csv(options) if options.delimiter == '\t' => ".tsv",
            Self::Csv(_) => ".csv",
            Self::Json(options) => match options.shape {
                JsonShape::Array => ".json",
                JsonShape::Lines => ".jsonl",
            },
            Self::Sql(_) => ".sql",
            Self::Excel(_) => ".xlsx",
        }
    }

    /// Whether one file can hold several tables.
    pub fn takes_many(&self) -> bool {
        matches!(self, Self::Sql(_) | Self::Excel(_))
    }
}

/// What an export did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exported {
    pub rows: u64,
    pub bytes: u64,
    pub files: Vec<PathBuf>,
    /// What the user should know, although nothing failed.
    pub notes: Vec<String>,
}

impl Source {
    pub fn table(table: ObjectName) -> Self {
        Self::Table {
            table,
            columns: Vec::new(),
            filter: Filter::default(),
            sort: Vec::new(),
        }
    }

    pub fn name(&self) -> String {
        match self {
            Self::Table { table, .. } => table.name.clone(),
            Self::Query { name, .. } => name.clone(),
        }
    }
}

impl Export {
    /// What is wrong with the job itself.
    pub fn problem(&self) -> Option<String> {
        if self.sources.is_empty() {
            return Some("Choose at least one table.".into());
        }
        if let ExportFormat::Csv(options) = &self.format
            && let Some(problem) = options.problem()
        {
            return Some(problem.into());
        }
        if matches!(self.format, ExportFormat::Excel(_)) && self.compression != Compression::None {
            return Some("Excel files are compressed already.".into());
        }
        match &self.target {
            Target::Stdout if self.sources.len() > 1 && !self.format.takes_many() => {
                Some("Only SQL and Excel can hold several tables in one file.".into())
            }
            Target::File(path) if path.as_os_str().is_empty() => Some("Choose a file.".into()),
            _ => None,
        }
    }

    /// The SQL the user wrote, for asking whether it may run. Whatever else
    /// the job sends only reads.
    pub fn user_sql(&self) -> Vec<&str> {
        let mut statements = Vec::new();
        for source in &self.sources {
            if let Source::Query { sql, .. } = source {
                statements.push(sql.as_str());
            }
        }
        statements
    }

    pub fn start(self, connection: Connection) -> Running<Exported> {
        Running::start(move |control| self.run(&connection, control))
    }

    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Exported, JobError> {
        if let Some(problem) = self.problem() {
            return Err(JobError::invalid(problem));
        }
        let session = control.wait(connection.open_session().recv())?;
        let session = session.map_err(|_| closed())??;
        // Several tables should all be from the same moment.
        let together = self.sources.len() > 1 && self.user_sql().is_empty();
        if together {
            let begin = connection.dialect().begin(Isolation::RepeatableRead);
            control.wait(session.fetch(&begin))??;
        }
        let mut files = Files::new(self, connection.dialect());
        files.begins_late = !connection.capabilities().transactional_ddl;
        files.definitions = self.definitions(connection, control)?;
        if let Some(folder) = is_folder(self)
            && !folder.exists()
        {
            std::fs::create_dir(folder).map_err(|e| JobError::file(folder, "created", &e))?;
        }
        for source in &self.sources {
            let what = source.name();
            let reading = Reading::start(source, &self.format, connection, &session, control)
                .map_err(|error| error.during(&what))?;
            files
                .write(&what, reading, control)
                .map_err(|error| error.during(&what))?;
        }
        if together {
            control.wait(session.fetch("commit"))??;
        }
        files.finish()
    }

    fn definitions(
        &self,
        connection: &Connection,
        control: &Control,
    ) -> Result<Definitions, JobError> {
        if !matches!(&self.format, ExportFormat::Sql(options) if options.definitions) {
            return Ok(Definitions::default());
        }
        let tables = self.sources.iter().filter_map(|source| match source {
            Source::Table { table, .. } => Some(table.clone()),
            Source::Query { .. } => None,
        });
        definitions(connection, &tables.collect::<Vec<_>>(), control)
    }

    /// The first `rows` rows of the first source as they would be written.
    /// Excel files are shown as text with tabs.
    pub fn preview(
        &self,
        connection: &Connection,
        rows: u64,
        control: &Control,
    ) -> Result<String, JobError> {
        let Some(source) = self.sources.first() else {
            return Ok(String::new());
        };
        let session = control.wait(connection.open_session().recv())?;
        let session = session.map_err(|_| closed())??;
        let mut reading = Reading::start(source, &self.format, connection, &session, control)?;
        let (columns, dialect) = (std::mem::take(&mut reading.columns), connection.dialect());
        let mut writer = TextWriter::new(&self.format, &columns, &reading.target, dialect);
        let (mut out, mut done) = (String::new(), 0);
        let definitions = self.definitions(connection, control)?;
        write_script(&mut out, &definitions.before);
        writer.start(&mut out);
        'rows: while let Some(batch) = reading.next(control)? {
            for row in 0..batch.rows() {
                if done == rows {
                    break 'rows;
                }
                writer.row(&mut out, &reading.cells(&batch, row));
                done += 1;
            }
        }
        writer.finish(&mut out);
        write_script(&mut out, &definitions.after);
        Ok(out)
    }
}

fn write_script(out: &mut String, script: &Script) {
    if !script.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("{script}\n"));
    }
}

/// Writes rows that are in memory already. The job's own sources are ignored.
pub fn export_loaded(
    job: &Export,
    name: &str,
    columns: Vec<OutputColumn>,
    target: SqlTarget,
    rows: impl IntoIterator<Item = RowBatch>,
    dialect: &'static dyn Dialect,
    control: &Control,
) -> Result<Exported, JobError> {
    let mut files = Files::new(job, dialect);
    let mut rows = rows.into_iter();
    let reading = Reading {
        kept: (0..columns.len()).collect(),
        columns,
        target,
        total: None,
        from: From::Memory(Box::new(move || rows.next())),
    };
    files.write(name, reading, control)?;
    files.finish()
}

/// Like [`Export::preview`], for rows that are in memory.
pub fn preview_loaded(
    format: &ExportFormat,
    columns: &[OutputColumn],
    target: &SqlTarget,
    rows: impl IntoIterator<Item = RowBatch>,
    dialect: &dyn Dialect,
) -> String {
    let mut writer = TextWriter::new(format, columns, target, dialect);
    let mut out = String::new();
    writer.start(&mut out);
    for batch in rows {
        for row in 0..batch.rows() {
            let cells: Vec<_> = (0..columns.len()).map(|ix| batch.value(row, ix)).collect();
            writer.row(&mut out, &cells);
        }
    }
    writer.finish(&mut out);
    out
}

pub(super) fn closed() -> JobError {
    JobError::new(super::ErrorKind::Connection, "The connection was closed.")
}

/// One source while it is read.
struct Reading<'a> {
    columns: Vec<OutputColumn>,
    /// The columns of a batch to write.
    kept: Vec<usize>,
    target: SqlTarget,
    total: Option<u64>,
    from: From<'a>,
}

enum From<'a> {
    Server(Query),
    Memory(Box<dyn FnMut() -> Option<RowBatch> + 'a>),
}

impl<'a> Reading<'a> {
    fn start(
        source: &Source,
        format: &ExportFormat,
        connection: &Connection,
        session: &Session,
        control: &Control,
    ) -> Result<Self, JobError> {
        let dialect = connection.dialect();
        let describe = |table: &ObjectName| -> Result<Option<TableDetails>, JobError> {
            let details = control.wait(connection.describe_table(table).recv())?;
            Ok(details.map_err(|_| closed())??)
        };
        let is_sql = matches!(format, ExportFormat::Sql(_));
        let (sql, details, target) = match source {
            Source::Table {
                table,
                columns,
                filter,
                sort,
            } => {
                let details = describe(table)?
                    .ok_or_else(|| JobError::invalid(format!("There is no table {table}.")))?;
                let sql = select(&details, columns, filter, sort, is_sql, dialect)?;
                (sql, Some(details), table.clone())
            }
            Source::Query { sql, table, .. } => {
                let details = match table {
                    Some(table) if is_sql => describe(table)?,
                    _ => None,
                };
                let unknown = || ObjectName::new("", "table_name");
                (sql.clone(), details, table.clone().unwrap_or_else(unknown))
            }
        };
        let origin = match source {
            Source::Table { .. } => Origin::App,
            Source::Query { .. } => Origin::User,
        };
        let query = session.run(Request {
            sql,
            origin,
            page: usize::MAX,
            begin: None,
        });
        let columns = loop {
            match control.wait(query.events().recv())? {
                Ok(QueryEvent::Columns(columns)) => break columns,
                Ok(QueryEvent::Failed(error)) => return Err(error.into()),
                Ok(QueryEvent::Finished { .. }) => {
                    return Err(JobError::invalid("The query returns no rows to export."));
                }
                Ok(_) => {}
                Err(_) => return Err(closed()),
            }
        };
        let known = |name: &str| details.as_ref().and_then(|d| d.relation.column(name));
        let is_computed = |name: &str| {
            let generated = known(name).map(|column| &column.generated);
            matches!(
                generated,
                Some(Generated::Stored(_) | Generated::Virtual(_))
            )
        };
        let kept: Vec<_> = (0..columns.len())
            .filter(|ix| !is_sql || !is_computed(&columns[*ix].name))
            .collect();
        if is_sql && kept.is_empty() && !columns.is_empty() {
            return Err(JobError::invalid(
                "The database computes these columns by itself.",
            ));
        }
        let columns: Vec<OutputColumn> = kept.iter().map(|ix| (&columns[*ix]).into()).collect();
        let overrides_identity = columns.iter().any(|column| {
            known(&column.name).is_some_and(|known| known.generated == Generated::IdentityAlways)
        });
        let is_whole =
            matches!(source, Source::Table { filter, .. } if *filter == Filter::default());
        Ok(Self {
            columns,
            kept,
            target: SqlTarget {
                name: target,
                overrides_identity,
            },
            total: details
                .filter(|_| is_whole)
                .and_then(|details| details.relation.estimated_rows)
                .filter(|rows| *rows > 0),
            from: From::Server(query),
        })
    }

    fn next(&mut self, control: &Control) -> Result<Option<RowBatch>, JobError> {
        let query = match &mut self.from {
            From::Server(query) => query,
            From::Memory(next) => {
                control.check()?;
                return Ok(next());
            }
        };
        loop {
            match control.wait(query.events().recv())? {
                Ok(QueryEvent::Rows(batch)) => return Ok(Some(batch)),
                Ok(QueryEvent::Failed(error)) => return Err(error.into()),
                Ok(QueryEvent::Finished { .. }) => return Ok(None),
                Ok(QueryEvent::Columns(_)) => {
                    return Err(JobError::invalid(
                        "The query returns more than one result. Export them one by one.",
                    ));
                }
                Ok(_) => {}
                Err(_) => return Err(closed()),
            }
        }
    }

    fn cells<'b>(&self, batch: &'b RowBatch, row: usize) -> Vec<Cell<'b>> {
        self.kept.iter().map(|ix| batch.value(row, *ix)).collect()
    }
}

/// The query for a table, without what an `INSERT` couldn't write.
fn select(
    details: &TableDetails,
    wanted: &[String],
    filter: &Filter,
    sort: &[Sort],
    for_insert: bool,
    dialect: &dyn Dialect,
) -> Result<String, JobError> {
    let mut columns: Vec<TableColumn> = match wanted {
        [] => details.columns(),
        wanted => {
            let find = |name: &String| {
                let column = details.relation.column(name).map(TableColumn::from);
                column.ok_or_else(|| {
                    JobError::invalid(format!("{} has no column “{name}”.", details.name))
                })
            };
            wanted.iter().map(find).collect::<Result<_, _>>()?
        }
    };
    if for_insert {
        columns.retain(|column| {
            let known = details.relation.column(&column.name);
            !known.is_some_and(|known| {
                matches!(
                    known.generated,
                    Generated::Stored(_) | Generated::Virtual(_)
                )
            })
        });
    }
    if columns.is_empty() {
        return Err(JobError::invalid(format!(
            "{} has no columns to export.",
            details.name
        )));
    }
    let query = TableQuery {
        table: details.name.clone(),
        columns,
        filter: filter.clone(),
        sort: sort.to_vec(),
        ..TableQuery::default()
    };
    query.select(dialect).map_err(JobError::invalid)
}

/// Any format that is text.
pub(super) enum TextWriter<'a> {
    Csv(&'a [OutputColumn], CsvOptions),
    Rows(RowWriter<'a>),
}

impl<'a> TextWriter<'a> {
    pub fn new(
        format: &ExportFormat,
        columns: &'a [OutputColumn],
        target: &SqlTarget,
        dialect: &'a dyn Dialect,
    ) -> Self {
        let format = match format {
            ExportFormat::Csv(options) => return Self::Csv(columns, options.clone()),
            ExportFormat::Excel(options) => {
                let options = CsvOptions {
                    delimiter: '\t',
                    header: options.header,
                    ..CsvOptions::default()
                };
                return Self::Csv(columns, options);
            }
            ExportFormat::Json(options) => {
                let names = !options.without_names;
                match options.shape {
                    JsonShape::Array => Format::Json { names },
                    JsonShape::Lines => Format::JsonLines { names },
                }
            }
            ExportFormat::Sql(options) => Format::Insert {
                table: target.clone(),
                rows_per_statement: options.rows_per_statement.max(1),
            },
        };
        Self::Rows(RowWriter::new(format, columns, dialect))
    }

    pub fn start(&mut self, out: &mut String) {
        match self {
            Self::Csv(columns, options) => options.start(out, columns),
            Self::Rows(writer) => writer.start(out),
        }
    }

    pub fn row(&mut self, out: &mut String, cells: &[Cell]) {
        match self {
            Self::Csv(_, options) => options.row(out, cells),
            Self::Rows(writer) => writer.row(out, cells),
        }
    }

    pub fn finish(&mut self, out: &mut String) {
        if let Self::Rows(writer) = self {
            writer.finish(out);
        }
    }
}

const FLUSH_AT: usize = 256 * 1024;

/// Every file of an export, none of which has its name yet.
struct Files<'a> {
    job: &'a Export,
    dialect: &'static dyn Dialect,
    /// The file that takes one table after another.
    open: Option<Output>,
    workbook: Option<Workbook>,
    finished: Vec<Finished>,
    names: Vec<String>,
    definitions: Definitions,
    /// Creating a table ends the transaction, so it can only begin after that.
    begins_late: bool,
    exported: Exported,
}

impl<'a> Files<'a> {
    fn new(job: &'a Export, dialect: &'static dyn Dialect) -> Self {
        Self {
            job,
            dialect,
            open: None,
            workbook: None,
            finished: Vec::new(),
            names: Vec::new(),
            definitions: Definitions::default(),
            begins_late: false,
            exported: Exported::default(),
        }
    }

    /// The place for the next table, if it isn't added to the last.
    fn target(&mut self, name: &str) -> Target {
        let path = match &self.job.target {
            Target::File(path) if !self.job.format.takes_many() && self.job.sources.len() > 1 => {
                path
            }
            target => return target.clone(),
        };
        let extension = self.job.format.extension();
        let packed = self.job.compression.extension();
        let clean = file_name(name, &self.names);
        self.names.push(clean.to_lowercase());
        Target::File(path.join(format!("{clean}{extension}{packed}")))
    }

    fn create(&mut self, name: &str) -> Result<Output, JobError> {
        let target = self.target(name);
        if let Target::File(path) = &target {
            self.exported.files.push(path.clone());
        }
        Output::create(&target, self.job.if_exists, self.job.compression)
    }

    fn write(&mut self, name: &str, reading: Reading, control: &Control) -> Result<(), JobError> {
        control.progress(|progress| {
            progress.step = name.to_owned();
            progress.thousandths = None;
        });
        match &self.job.format {
            ExportFormat::Excel(_) => self.write_sheets(name, reading, control),
            _ => self.write_text(name, reading, control),
        }
    }

    fn report(&mut self, rows: u64, done: u64, total: Option<u64>, control: &Control) {
        self.exported.rows += rows;
        let all = self.exported.rows;
        control.progress(|progress| {
            progress.rows = all;
            // The total is a guess, so it never claims to be done.
            progress.thousandths = total.map(|total| (done * 1000 / total).min(990) as u16);
        });
    }

    fn write_text(
        &mut self,
        name: &str,
        mut reading: Reading,
        control: &Control,
    ) -> Result<(), JobError> {
        let is_first = self.open.is_none();
        let mut output = match self.open.take() {
            Some(output) => output,
            None => self.create(name)?,
        };
        let columns = std::mem::take(&mut reading.columns);
        let format = &self.job.format;
        let mut writer = TextWriter::new(format, &columns, &reading.target, self.dialect);
        let mut out = String::with_capacity(FLUSH_AT * 2);
        let in_transaction = matches!(format, ExportFormat::Sql(options) if options.transaction);
        let begin = format!("{};\n", self.dialect.begin(Isolation::Default));
        if is_first && in_transaction && !self.begins_late {
            out.push_str(&begin);
        }
        if is_first
            && in_transaction
            && let Some(defer) = self.dialect.defer_keys()
        {
            out.push_str(&format!("{defer};\n"));
        }
        if is_first {
            write_script(&mut out, &self.definitions.before);
        }
        if is_first && in_transaction && self.begins_late {
            out.push_str(&begin);
        }
        writer.start(&mut out);
        let (mut done, mut cells) = (0, Vec::new());
        while let Some(batch) = reading.next(control)? {
            for row in 0..batch.rows() {
                cells.clear();
                cells.extend(reading.kept.iter().map(|ix| batch.value(row, *ix)));
                writer.row(&mut out, &cells);
                if out.len() >= FLUSH_AT {
                    output.write(out.as_bytes())?;
                    out.clear();
                }
            }
            cells = Vec::new();
            done += batch.rows() as u64;
            self.report(batch.rows() as u64, done, reading.total, control);
        }
        writer.finish(&mut out);
        output.write(out.as_bytes())?;
        match format.takes_many() {
            true => self.open = Some(output),
            false => self.finished.push(output.finish()?),
        }
        Ok(())
    }

    fn write_sheets(
        &mut self,
        name: &str,
        mut reading: Reading,
        control: &Control,
    ) -> Result<(), JobError> {
        let ExportFormat::Excel(options) = &self.job.format else {
            return Ok(());
        };
        if self.open.is_none() {
            // Created first, so that a bad place is noticed before the work.
            self.open = Some(self.create(name)?);
        }
        let mut workbook = match self.workbook.take() {
            Some(workbook) => workbook,
            None => Workbook::new(scratch()?, options.header, options.dates),
        };
        let mut sheet = workbook.sheet(name, &reading.columns)?;
        let (mut done, mut names): (_, Vec<String>) = (0, Vec::new());
        while let Some(batch) = reading.next(control)? {
            for row in 0..batch.rows() {
                if sheet.is_full() {
                    let next: Sheet = workbook.sheet(name, &reading.columns)?;
                    names.push(next.name.clone());
                    workbook.end(std::mem::replace(&mut sheet, next))?;
                }
                workbook.row(&mut sheet, &reading.cells(&batch, row))?;
            }
            done += batch.rows() as u64;
            self.report(batch.rows() as u64, done, reading.total, control);
        }
        workbook.end(sheet)?;
        if !names.is_empty() {
            self.exported.notes.push(format!(
                "Excel allows only {MAX_ROWS} rows in a sheet, so {name} goes on in the {} {}.",
                if names.len() == 1 { "sheet" } else { "sheets" },
                names
                    .iter()
                    .map(|name| format!("“{name}”"))
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        self.workbook = Some(workbook);
        Ok(())
    }

    fn finish(mut self) -> Result<Exported, JobError> {
        if let Some(mut output) = self.open.take() {
            match self.workbook.take() {
                Some(workbook) => copy_scratch(workbook.finish()?, &mut output)?,
                None => {
                    let mut end = String::new();
                    if !self.definitions.after.is_empty() {
                        end = format!("\n{}\n", self.definitions.after);
                    }
                    if matches!(&self.job.format, ExportFormat::Sql(o) if o.transaction) {
                        end.push_str("commit;\n");
                    }
                    output.write(end.as_bytes())?;
                }
            }
            self.finished.push(output.finish()?);
        }
        for file in self.finished {
            self.exported.bytes += file.publish()?;
        }
        Ok(self.exported)
    }
}

/// A name that is fine on every system and that no other file has.
fn file_name(wanted: &str, taken: &[String]) -> String {
    let clean: String = wanted
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .take(80)
        .collect();
    let clean = match clean.trim_matches(['.', ' ']) {
        "" => "table",
        name => name,
    };
    let mut name = clean.to_owned();
    let mut number = 2;
    while taken.contains(&name.to_lowercase()) {
        name = format!("{clean}_{number}");
        number += 1;
    }
    name
}

/// Proposes a file name for these sources.
pub fn suggest_name(sources: &[Source], format: &ExportFormat, compression: Compression) -> String {
    let name = match sources {
        [source] => file_name(&source.name(), &[]),
        _ if format.takes_many() => "export".into(),
        _ => return "export".into(),
    };
    format!("{name}{}{}", format.extension(), compression.extension())
}

/// Whether the target is a folder that gets a file for each source.
pub fn is_folder(job: &Export) -> Option<&Path> {
    match &job.target {
        Target::File(path) if !job.format.takes_many() && job.sources.len() > 1 => Some(path),
        _ => None,
    }
}
