//! Runs SQL from a file or a text, and writes what it returns.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{
    Control, ErrorKind, ExportFormat, IfExists, JobError, Output, Running, Target, compression_of,
    export::{TextWriter, closed},
    open_input,
};
use crate::{
    Connection, Origin, QueryError, QueryEvent, Request,
    catalog::ObjectName,
    data::{OutputColumn, SqlTarget},
    dialect::Isolation,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSql {
    pub sql: Sql,
    /// How rows are written. Excel isn't possible here.
    pub format: ExportFormat,
    /// Several results follow one another, with an empty line between.
    pub target: Target,
    #[serde(default)]
    pub if_exists: IfExists,
    /// Everything or nothing.
    #[serde(default)]
    pub transaction: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sql {
    Text(String),
    /// Read when the job runs. It may be compressed.
    File(PathBuf),
}

impl Sql {
    pub fn read(&self) -> Result<String, JobError> {
        let path = match self {
            Self::Text(text) => return Ok(text.clone()),
            Self::File(path) => path,
        };
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut open_input(path)?.reader, &mut bytes)
            .map_err(|error| JobError::file(path, "read", &error))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| JobError::data(format!("{} isn't UTF-8 text.", path.display())))?;
        Ok(match text.strip_prefix('\u{feff}') {
            Some(text) => text.to_owned(),
            None => text,
        })
    }
}

/// What the SQL did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ran {
    pub statements: u64,
    /// Rows written.
    pub rows: u64,
}

impl RunSql {
    pub fn problem(&self) -> Option<String> {
        match &self.format {
            ExportFormat::Excel(_) => {
                Some("Excel files are for exports. Export the query instead.".into())
            }
            ExportFormat::Csv(options) => options.problem().map(Into::into),
            _ => None,
        }
    }

    pub fn start(self, connection: Connection) -> Running<Ran> {
        Running::start(move |control| self.run(&connection, control))
    }

    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Ran, JobError> {
        if let Some(problem) = self.problem() {
            return Err(JobError::invalid(problem));
        }
        self.run_text(&self.sql.read()?, connection, control)
    }

    /// Runs this text instead of reading it again, for whoever has checked it.
    pub fn run_text(
        &self,
        sql: &str,
        connection: &Connection,
        control: &Control,
    ) -> Result<Ran, JobError> {
        let dialect = connection.dialect();
        let mut output =
            Output::create(&self.target, self.if_exists, compression_of(&self.target))?;
        let session = super::import::open(connection, control)?;
        if self.transaction {
            let begin = match connection.profile().params.read_only {
                true => dialect.begin(Isolation::Default),
                false => dialect.begin_writing().to_owned(),
            };
            control.wait(session.fetch(&begin))??;
        }
        let query = session.run(Request {
            sql: sql.to_owned(),
            origin: Origin::User,
            page: usize::MAX,
            begin: None,
        });
        let target = SqlTarget {
            name: ObjectName::new("", "table_name"),
            overrides_identity: false,
        };
        let mut ran = Ran::default();
        // The columns of the result that is being written.
        let mut columns: Vec<OutputColumn> = Vec::new();
        let mut results = 0;
        loop {
            // A writer lives for one result.
            let mut writer = TextWriter::new(&self.format, &columns, &target, dialect);
            let mut out = String::new();
            let is_open = !columns.is_empty();
            if is_open {
                if results > 0 {
                    out.push('\n');
                }
                results += 1;
                writer.start(&mut out);
            }
            let next = loop {
                match control.wait(query.events().recv())? {
                    Ok(QueryEvent::Columns(next)) => {
                        break Some(next.iter().map(OutputColumn::from).collect());
                    }
                    Ok(QueryEvent::Rows(batch)) => {
                        for row in 0..batch.rows() {
                            let cells: Vec<_> =
                                (0..columns.len()).map(|ix| batch.value(row, ix)).collect();
                            writer.row(&mut out, &cells);
                        }
                        output.write(out.as_bytes())?;
                        out.clear();
                        ran.rows += batch.rows() as u64;
                        control.progress(|progress| progress.rows = ran.rows);
                    }
                    Ok(QueryEvent::StatementDone(done)) => {
                        ran.statements += 1;
                        if let Some(tag) = done.tag {
                            control.line(tag);
                        }
                        if is_open {
                            break Some(Vec::new());
                        }
                    }
                    Ok(QueryEvent::Notice(notice)) => {
                        control.line(format!("{}: {}", notice.severity, notice.message));
                    }
                    Ok(QueryEvent::Failed(error)) => return Err(place(&error, sql)),
                    Ok(QueryEvent::Finished { .. }) => break None,
                    Ok(QueryEvent::Paused) => {}
                    Err(_) => return Err(closed()),
                }
            };
            if is_open {
                writer.finish(&mut out);
                output.write(out.as_bytes())?;
            }
            match next {
                Some(next) => columns = next,
                None => break,
            }
        }
        if self.transaction {
            control.wait(session.fetch("commit"))??;
        }
        output.commit()?;
        Ok(ran)
    }
}

/// Says in which line it went wrong.
fn place(error: &QueryError, sql: &str) -> JobError {
    let line = error.offset.and_then(|offset| sql.get(..offset));
    let message = match line {
        Some(before) => {
            let line = before.matches('\n').count() + 1;
            format!("Line {line}: {}", error.message)
        }
        None => error.message.clone(),
    };
    JobError::new(ErrorKind::Database, message)
}
