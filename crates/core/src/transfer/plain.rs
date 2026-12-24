//! Runs a backup that is a file with statements.
//!
//! `psql` could do it too, but it also runs commands of the system that such a
//! file may hold. Here everything goes through a session, like all other SQL.

use std::{
    io::{BufRead as _, BufReader},
    path::Path,
};

use bytes::Bytes;

use super::{
    Content, Control, ErrorKind, JobError, Restore, RestoreErrors, export::closed, open_input,
};
use crate::{Connection, Dialect, Origin, QueryEvent, Request, Session, dialect::StatementClass};

pub fn restore(
    job: &Restore,
    connection: &Connection,
    control: &Control,
) -> Result<Vec<String>, JobError> {
    if job.items.is_some() || job.content != Content::All || job.clean {
        return Err(JobError::invalid(
            "A backup made of SQL can only be restored as a whole.",
        ));
    }
    let session = super::import::open(connection, control)?;
    let dialect = connection.dialect();
    let run = |sql: &str| control.wait(session.fetch(sql));
    let in_one = job.on_error == RestoreErrors::TakeBack;
    if in_one {
        run(dialect.begin_writing())??;
        if let Some(defer) = dialect.defer_keys() {
            run(defer)??;
        }
    }
    let mut reader = Reader::open(&job.file, control)?;
    let mut problems = Vec::new();
    while let Some(statement) = reader.statement(dialect)? {
        // The file's own transaction would end this one too early.
        if in_one && is_frame(&statement.sql, dialect) {
            continue;
        }
        let first = statement.line;
        let done = match statement.has_rows {
            true => copy(&statement.sql, &session, &mut reader, control),
            false => execute(&statement.sql, &session, control),
        };
        match done {
            Ok(()) => {}
            Err(error) if error.kind == ErrorKind::Database => {
                let problem = format!("Line {first}: {}", error.message);
                if job.on_error != RestoreErrors::Skip {
                    return Err(JobError::new(ErrorKind::Database, problem));
                }
                control.line(problem.clone());
                problems.push(problem);
            }
            Err(error) => return Err(error),
        }
    }
    if in_one {
        run("commit")??;
    }
    Ok(problems)
}

/// Whether the statement begins or ends a transaction.
fn is_frame(sql: &str, dialect: &dyn Dialect) -> bool {
    let first: String = sql.chars().take_while(char::is_ascii_alphabetic).collect();
    let words = ["begin", "start", "commit", "end"];
    dialect.classify(sql) == StatementClass::Transaction
        && words.iter().any(|word| first.eq_ignore_ascii_case(word))
}

fn execute(sql: &str, session: &Session, control: &Control) -> Result<(), JobError> {
    let query = session.run(Request {
        sql: sql.to_owned(),
        origin: Origin::User,
        page: usize::MAX,
        begin: None,
    });
    loop {
        match control.wait(query.events().recv())? {
            Ok(QueryEvent::Failed(error)) => return Err(error.into()),
            Ok(QueryEvent::Finished { .. }) => return Ok(()),
            Ok(_) => {}
            Err(_) => return Err(closed()),
        }
    }
}

fn copy(
    sql: &str,
    session: &Session,
    reader: &mut Reader,
    control: &Control,
) -> Result<(), JobError> {
    let sender = session.copy_in(sql);
    let mut wanted = true;
    // The rows must be passed over even if nobody takes them.
    while let Some(rows) = reader.rows()? {
        if wanted {
            wanted = control.wait(sender.send(Bytes::from(rows)))?;
        } else {
            control.check()?;
        }
    }
    let done = control.wait(sender.finish())?;
    done.map(drop).map_err(|failed| failed.error.into())
}

struct Statement {
    sql: String,
    line: u64,
    /// Rows for `COPY` follow in the file.
    has_rows: bool,
}

struct Reader<'a> {
    input: BufReader<Box<dyn std::io::Read + Send>>,
    path: &'a Path,
    control: &'a Control,
    line: u64,
    /// Statements found, the next one last.
    ready: Vec<Statement>,
}

impl<'a> Reader<'a> {
    fn open(path: &'a Path, control: &'a Control) -> Result<Self, JobError> {
        let input = open_input(path)?;
        Ok(Self {
            input: BufReader::with_capacity(256 * 1024, Box::new(input.reader)),
            path,
            control,
            line: 0,
            ready: Vec::new(),
        })
    }

    fn next_line(&mut self, out: &mut Vec<u8>) -> Result<bool, JobError> {
        let read = self.input.read_until(b'\n', out);
        let read = read.map_err(|error| JobError::file(self.path, "read", &error))?;
        self.line += u64::from(read > 0);
        Ok(read > 0)
    }

    fn statement(&mut self, dialect: &dyn Dialect) -> Result<Option<Statement>, JobError> {
        if let Some(ready) = self.ready.pop() {
            return Ok(Some(ready));
        }
        let mut bytes = Vec::new();
        let mut start = self.line + 1;
        loop {
            self.control.check()?;
            let before = bytes.len();
            let more = self.next_line(&mut bytes)?;
            let line = &bytes[before..];
            // Commands for `psql`, which newer versions of `pg_dump` write.
            if more && before == 0 && line.starts_with(b"\\") {
                let command = String::from_utf8_lossy(line).trim_end().to_owned();
                let harmless = ["\\restrict ", "\\unrestrict "];
                if !harmless.iter().any(|known| command.starts_with(known)) {
                    let name = command.split(' ').next().unwrap_or_default();
                    return Err(JobError::data(format!(
                        "Line {}: “{name}” is a command for psql, which can't run here.",
                        self.line
                    )));
                }
                bytes.clear();
                start = self.line + 1;
                continue;
            }
            if more && before == 0 && (line.trim_ascii().is_empty() || line.starts_with(b"--")) {
                bytes.clear();
                start = self.line + 1;
                continue;
            }
            if more && !line.trim_ascii_end().ends_with(b";") {
                continue;
            }
            let line = self.line;
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| JobError::data(format!("Line {line}: this isn't UTF-8 text.")))?;
            // Whether the semicolon ends a statement, or is in the middle of a
            // text, shows in what comes after it.
            const PROBE: &str = "probe";
            let probed = format!("{text}\n{PROBE}");
            let mut found = dialect.split(&probed);
            let is_complete = found
                .pop()
                .is_some_and(|last| &probed[last.body.clone()] == PROBE);
            if more && !is_complete {
                continue;
            }
            let found = match is_complete {
                true => found,
                false => dialect.split(text),
            };
            self.ready = found
                .iter()
                .rev()
                .map(|statement| {
                    let sql = &text[statement.body.clone()];
                    let above = text[..statement.body.start].matches('\n').count() as u64;
                    Statement {
                        sql: sql.to_owned(),
                        line: start + above,
                        has_rows: takes_rows(sql),
                    }
                })
                .collect();
            match self.ready.pop() {
                Some(first) => return Ok(Some(first)),
                None if !more => return Ok(None),
                None => {
                    bytes.clear();
                    start = self.line + 1;
                }
            }
        }
    }

    /// The next rows of `COPY`, until the line that ends them.
    fn rows(&mut self) -> Result<Option<Vec<u8>>, JobError> {
        const PIECE: usize = 256 * 1024;
        // The end was found together with the last rows.
        if self.ready.pop_if(|next| next.sql.is_empty()).is_some() {
            return Ok(None);
        }
        let mut rows = Vec::with_capacity(PIECE + 1024);
        while rows.len() < PIECE {
            let before = rows.len();
            if !self.next_line(&mut rows)? {
                return Err(JobError::data("The file ends in the middle of its rows."));
            }
            if rows[before..].trim_ascii_end() == b"\\." {
                rows.truncate(before);
                self.ready.push(Statement {
                    sql: String::new(),
                    line: 0,
                    has_rows: false,
                });
                break;
            }
        }
        Ok(Some(rows))
    }
}

fn takes_rows(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    lower.starts_with("copy ") && lower.trim_end().ends_with(" from stdin")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver;

    #[test]
    fn statements_and_rows() {
        let text = "--\n-- PostgreSQL database dump\n--\n\\restrict abc\n\nSET a = 1;\n\
            CREATE FUNCTION f() AS $$\nbegin;\nend;\n$$;\nselect 1; select ';\n;';\n\
            COPY a.b (c) FROM stdin;\n1;\n\\.\n\nCOPY a.b (c) FROM stdin;\n\\.\n\\unrestrict abc\n\
            select 'last'";
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), text).unwrap();
        let path = file.path().to_owned();
        let read = crate::transfer::Running::start(move |control| {
            let mut reader = Reader::open(&path, control)?;
            let dialect = driver::by_id("postgres").unwrap().dialect();
            let mut found = Vec::new();
            while let Some(statement) = reader.statement(dialect)? {
                found.push((statement.line, statement.sql));
                while statement.has_rows
                    && let Some(rows) = reader.rows()?
                {
                    found.push((0, String::from_utf8(rows).unwrap()));
                }
            }
            Ok(found)
        });
        let found = read.result_blocking().unwrap();
        let wanted = [
            (6, "SET a = 1"),
            (7, "CREATE FUNCTION f() AS $$\nbegin;\nend;\n$$"),
            (11, "select 1"),
            (11, "select ';\n;'"),
            (13, "COPY a.b (c) FROM stdin"),
            (0, "1;\n"),
            (17, "COPY a.b (c) FROM stdin"),
            (0, ""),
            (20, "select 'last'"),
        ];
        assert_eq!(found, wanted.map(|(line, sql)| (line, sql.to_owned())));
    }
}
