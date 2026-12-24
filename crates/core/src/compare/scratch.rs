//! Finds out what a script defines, by running it in an empty database that
//! is made for the occasion and dropped again.
//!
//! That is on the server, unless the program can do it alone, see
//! [`Workbench`].

use std::{fmt, sync::Arc, time::Duration};

use uuid::Uuid;

use super::{
    Loaded,
    schema::respell::{Speller, qualifiers},
};
use crate::{
    Connection, Dialect, QueryError,
    catalog::*,
    dialect::{Risk, TokenKind, tokens},
    transfer::{Control, JobError, closed},
};

/// A database of the program's own, which is gone as soon as a script was tried
/// out. Nothing in the script may reach anything else.
pub trait Workbench: Send + Sync {
    /// The schema that is there after these statements. An error comes with
    /// the place of the statement that it is about.
    fn define(
        &self,
        statements: &[String],
        control: &Control,
    ) -> Result<Schema, (usize, QueryError)>;

    /// The definition that is meant by a statement which looks like no more
    /// than a new row.
    fn hidden(&self, sql: &str) -> Option<String>;
}

/// A script, made ready to run where it can't harm anything.
#[derive(Debug, Clone)]
pub struct Scratch {
    /// The name of the database.
    pub database: String,
    /// What runs in it, one statement each.
    statements: Vec<String>,
    /// Where each statement stands in the script, as the number of its line.
    lines: Vec<usize>,
    /// What was left out.
    notes: Vec<String>,
    place: Place,
}

/// Where a script is tried out.
#[derive(Clone)]
enum Place {
    /// With what makes the database there, and drops it.
    Server {
        create: String,
        drop: String,
    },
    Here(&'static dyn Workbench),
}

impl fmt::Debug for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Server { .. } => "Server",
            Self::Here(_) => "Here",
        })
    }
}

/// What to do with a statement of the script.
enum Verdict {
    Run,
    /// It has no say in what is defined.
    Skip,
    /// The same, but somebody could wonder.
    Leave(&'static str),
}

/// Opens every `/*! … */`, whose content the server may run. Everything stays
/// at its place.
fn unfold(sql: &str, dialect: &dyn Dialect) -> String {
    let mut out = sql.to_owned();
    loop {
        let folded = tokens(&out, dialect.lex_rules())
            .find(|token| {
                let text = &out[token.range.clone()];
                token.kind != TokenKind::Comment
                    && (text.starts_with("/*!") || text.starts_with("/*M!"))
            })
            .map(|token| token.range);
        let Some(range) = folded else {
            return out;
        };
        let text = &out[range.clone()];
        let mark = text.find('!').map_or(0, |at| at + 1);
        let digits = text[mark..].bytes().take_while(u8::is_ascii_digit).count();
        let start = mark + digits;
        out.replace_range(range.start..range.start + start, &" ".repeat(start));
        if out[..range.end].ends_with("*/") {
            out.replace_range(range.end - 2..range.end, "  ");
        }
    }
}

/// The first words of a statement, in lower case, without comments.
fn words(sql: &str, dialect: &dyn Dialect) -> Vec<String> {
    let found = tokens(sql, dialect.lex_rules());
    let found = found.filter(|token| token.kind != TokenKind::Comment);
    found.map(|token| sql[token.range].to_lowercase()).collect()
}

fn judge(sql: &str, dialect: &dyn Dialect) -> Verdict {
    let words = words(sql, dialect);
    let word = |ix: usize| words.get(ix).map_or("", String::as_str);
    let is_about = |names: &[&str]| words.iter().skip(1).take(3).any(|w| names.contains(&&**w));
    match word(0) {
        "" | "insert" | "update" | "delete" | "replace" | "copy" | "load" | "select" | "values"
        | "analyze" | "vacuum" | "refresh" | "begin" | "start" | "commit" | "end" | "rollback"
        | "savepoint" | "release" | "lock" | "unlock" | "show" | "explain" | "use" | "flush"
        | "optimize" | "check" | "reindex" | "cluster" | "pragma" => Verdict::Skip,
        "grant" | "revoke" | "reassign" => Verdict::Leave("privileges"),
        "alter" if words.windows(2).any(|pair| pair == ["owner", "to"]) => Verdict::Leave("owners"),
        "alter" if word(1) == "default" && word(2) == "privileges" => Verdict::Leave("privileges"),
        // They belong to the whole server.
        "create" | "alter" | "drop"
            if matches!(
                word(1),
                "database" | "role" | "user" | "group" | "tablespace"
            ) || is_about(&["subscription", "system", "instance", "logfile"])
                || (matches!(word(1), "undo" | "resource" | "server")
                    && dialect.ignores_case()) =>
        {
            Verdict::Leave("databases, users, and settings of the server")
        }
        // Anything but this session.
        "set" | "reset" => match dialect.risk(sql) {
            Risk::Reads if !is_about(&["role", "authorization", "password"]) => Verdict::Run,
            _ => Verdict::Skip,
        },
        "create" | "alter" | "drop" | "comment" | "do" | "security" | "import" | "rename" => {
            Verdict::Run
        }
        "truncate" => Verdict::Skip,
        _ => Verdict::Leave("statements that define nothing"),
    }
}

/// Blanks out the rows and commands that only the server's own program reads,
/// as `pg_dump` writes them. All else keeps its line.
fn without_rows(script: &str) -> String {
    let mut out = String::with_capacity(script.len());
    let mut in_rows = false;
    for line in script.split_inclusive('\n') {
        let text = line.trim_end();
        if in_rows {
            in_rows = text != "\\.";
            out.push('\n');
        } else if text.starts_with('\\') {
            out.push('\n');
        } else {
            let lower = text.to_ascii_lowercase();
            in_rows = lower.starts_with("copy ") && lower.ends_with("from stdin;");
            out.push_str(if in_rows { "\n" } else { line });
        }
    }
    out
}

impl Scratch {
    /// Reads a script for the server of `connection`. Nothing runs yet.
    ///
    /// `known` are the schemas on that server, and `like` the one that others
    /// are compared with.
    pub fn new(
        script: &str,
        connection: &Connection,
        known: &Catalog,
        like: Option<&Schema>,
    ) -> Result<Self, JobError> {
        let dialect = connection.dialect();
        let workbench = connection.driver().workbench();
        let has_schemas = !connection.capabilities().schemas_are_databases;
        let database = format!("otterbase_compare_{}", Uuid::new_v4().simple());
        let name = dialect.quote_identifier(&database);
        let script = match has_schemas {
            true => without_rows(script),
            false => script.to_owned(),
        };
        let on_server = || Place::Server {
            create: match (
                has_schemas,
                like.and_then(|schema| schema.collation.as_ref()),
            ) {
                (true, _) => format!("create database {name} template template0"),
                (false, Some(collation)) => format!("create database {name} collate {collation}"),
                (false, None) => format!("create database {name}"),
            },
            drop: match has_schemas {
                true => format!("drop database if exists {name} with (force)"),
                false => format!("drop database if exists {name}"),
            },
        };
        let mut scratch = Self {
            place: workbench.map_or_else(on_server, Place::Here),
            database,
            statements: Vec::new(),
            lines: Vec::new(),
            notes: Vec::new(),
        };
        let mut left: Vec<&str> = Vec::new();
        for statement in dialect.split(&script) {
            let sql = &script[statement.body.clone()];
            let hidden = workbench.and_then(|workbench| workbench.hidden(sql));
            let sql = hidden.as_deref().unwrap_or(sql);
            match judge(&unfold(sql, dialect), dialect) {
                Verdict::Run => {
                    let line = script[..statement.body.start].matches('\n').count() + 1;
                    scratch.statements.push(sql.to_owned());
                    scratch.lines.push(line);
                }
                Verdict::Skip => {}
                Verdict::Leave(what) if left.contains(&what) => {}
                Verdict::Leave(what) => left.push(what),
            }
        }
        if !left.is_empty() {
            let left = left.join("; ");
            scratch
                .notes
                .push(format!("Left out of the script: {left}."));
        }
        if !has_schemas {
            scratch.keep_inside(known, dialect)?;
        }
        if scratch.statements.is_empty() {
            return Err(JobError::data("The script defines nothing."));
        }
        Ok(scratch)
    }

    /// Where a statement can name another database, it must not reach one that
    /// is there.
    fn keep_inside(
        &mut self,
        known: &Catalog,
        dialect: &'static dyn Dialect,
    ) -> Result<(), JobError> {
        let named = |statements: &[String]| -> Vec<String> {
            let mut found: Vec<String> = Vec::new();
            for sql in statements {
                // An older server skips what is folded, so both count.
                let opened = unfold(sql, dialect);
                let names = qualifiers(sql, dialect).into_iter();
                for (name, _) in names.chain(qualifiers(&opened, dialect)) {
                    let mut schemas = known.schemas.iter();
                    let is_one = schemas.any(|schema| schema.name.eq_ignore_ascii_case(&name))
                        || matches!(
                            &*name.to_lowercase(),
                            "mysql" | "sys" | "performance_schema"
                        );
                    if is_one
                        && !name.eq_ignore_ascii_case("information_schema")
                        && !found.contains(&name)
                    {
                        found.push(name);
                    }
                }
            }
            found
        };
        let found = named(&self.statements);
        let is_system = |name: &String| {
            let schema = known.schema(name);
            schema.is_none_or(|schema| schema.system)
        };
        match &found[..] {
            [] => Ok(()),
            [one] if !is_system(one) => {
                let names = [(one.clone(), self.database.clone())];
                let speller = Speller {
                    names: &names,
                    dialect,
                };
                for sql in &mut self.statements {
                    let opened = unfold(sql, dialect);
                    speller.text_like(sql, &opened);
                }
                match named(&self.statements).is_empty() {
                    true => Ok(()),
                    false => Err(refused(&found)),
                }
            }
            _ => Err(refused(&found)),
        }
    }

    /// Everything that will run on the server, for asking whether it may. Empty
    /// if it doesn't get to see the script.
    pub fn sql(&self) -> String {
        let Place::Server { create, drop } = &self.place else {
            return String::new();
        };
        let mut all = vec![create.as_str()];
        all.extend(self.statements.iter().map(String::as_str));
        all.push(drop);
        all.join(";\n")
    }

    /// The same whenever it is asked, although each has a name of its own.
    pub(super) fn steady_sql(&self) -> String {
        self.sql().replace(&self.database, "otterbase_compare")
    }

    /// Makes the database, reads it, and drops it again, whatever happens.
    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Loaded, JobError> {
        control.check()?;
        control.progress(|progress| progress.step = "Trying out the script".into());
        let (create, drop) = match &self.place {
            Place::Server { create, drop } => (create, drop),
            Place::Here(workbench) => return self.run_here(*workbench, connection, control),
        };
        let result = self.try_run(create, connection, control);
        // Even if the job was cancelled, so this doesn't ask.
        let (owned, sql) = (connection.clone(), drop.clone());
        let dropped = connection.spawn(async move {
            let session = owned
                .new_session()
                .await
                .map_err(|error| error.to_string())?;
            let drop = session.fetch(&sql);
            match tokio::time::timeout(Duration::from_secs(20), drop).await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(error.message),
                Err(_) => Err("The server didn't answer.".to_owned()),
            }
        });
        let dropped = dropped.recv_blocking().unwrap_or(Ok(()));
        let mut loaded = result?;
        if let Err(error) = dropped {
            loaded.notes.push(format!(
                "The database {} couldn't be dropped again: {error}",
                self.database
            ));
        }
        Ok(loaded)
    }

    fn run_here(
        &self,
        workbench: &dyn Workbench,
        connection: &Connection,
        control: &Control,
    ) -> Result<Loaded, JobError> {
        let made = workbench.define(&self.statements, control);
        control.check()?;
        let schema = made.map_err(|(ix, error)| {
            JobError::from(error).during(format!("Line {}", self.lines[ix]))
        })?;
        Ok(Loaded {
            catalog: Arc::new(Catalog {
                schemas: vec![Arc::new(schema)],
                server: None,
            }),
            driver: connection.driver().id().to_owned(),
            version: connection.server().version.clone(),
            what: None,
            notes: self.notes.clone(),
        })
    }

    fn try_run(
        &self,
        create: &str,
        connection: &Connection,
        control: &Control,
    ) -> Result<Loaded, JobError> {
        control
            .wait(connection.metadata().fetch(create))?
            .map_err(|error| {
                let error = JobError::from(error);
                let what = "To find out what a script defines, it runs in a new database. \
                        That can't be created";
                error.during(what)
            })?;
        let (owned, name) = (connection.clone(), self.database.clone());
        let opened = connection.spawn(async move { owned.to_database(&name).await });
        let opened = control.wait(opened.recv())?.map_err(|_| closed())??;
        let session = control.wait(opened.open_session().recv())?;
        let session = session.map_err(|_| closed())??;
        for (sql, line) in self.statements.iter().zip(&self.lines) {
            let done = control.wait(session.fetch(sql))?;
            done.map_err(|error| JobError::from(error).during(format!("Line {line}")))?;
        }
        let is_schema = connection.capabilities().schemas_are_databases;
        let schemas = match is_schema {
            true => Schemas::Named(vec![self.database.clone()]),
            false => Schemas::User,
        };
        let mut loaded = Loaded::read(&opened, schemas, control)?;
        if is_schema {
            let mut catalog = Catalog::clone(&loaded.catalog);
            catalog
                .schemas
                .retain(|schema| schema.name == self.database);
            loaded.catalog = Arc::new(catalog);
        }
        loaded.what = None;
        loaded.notes.clone_from(&self.notes);
        Ok(loaded)
    }
}

fn refused(names: &[String]) -> JobError {
    JobError::invalid(format!(
        "The script names databases that are there: {}. To try it out without touching them, it \
         may name only one. Remove the names in front of the tables.",
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver;

    #[test]
    fn only_definitions_run() {
        for (id, sql, runs) in [
            ("postgres", "create table a (b int)", true),
            (
                "postgres",
                "/* x */ CREATE OR REPLACE FUNCTION a() ...",
                true,
            ),
            ("postgres", "set search_path = a", true),
            ("postgres", "set role admin", false),
            ("postgres", "alter table a owner to b", false),
            ("postgres", "create role a", false),
            ("postgres", "drop database a", false),
            ("postgres", "alter system set a = 1", false),
            (
                "postgres",
                "create subscription a connection '' publication b",
                false,
            ),
            ("postgres", "select setval('a', 1)", false),
            ("postgres", "create server a foreign data wrapper b", true),
            ("mysql", "create table a (b int)", true),
            ("mysql", "drop database a", false),
            ("mysql", "set global a = 1", false),
            ("mysql", "set @@global.a = 1", false),
            ("mysql", "set names utf8mb4", true),
            ("mysql", "set password = 'a'", false),
            ("mysql", "prepare a from 'drop database b'", false),
            ("mysql", "call a()", false),
            ("mysql", "use a", false),
        ] {
            let dialect = driver::by_id(id).unwrap().dialect();
            let is_run = matches!(judge(sql, dialect), Verdict::Run);
            assert_eq!(is_run, runs, "{id}: {sql}");
        }
    }

    #[test]
    fn folded_code_is_opened_in_its_place() {
        let dialect = driver::by_id("mysql").unwrap().dialect();
        for (sql, opened) in [
            (
                "/*!50003 CREATE*/ /*!50017 a*/ b",
                "         CREATE            a   b",
            ),
            ("/*M! é '*/' */ /* no */", "     é '*/'    /* no */"),
            ("select '/*! a */'", "select '/*! a */'"),
        ] {
            assert_eq!(unfold(sql, dialect), opened);
        }
    }

    #[test]
    fn rows_of_a_dump_are_blanked_out() {
        let dump = "\\restrict x\ncreate a;\nCOPY s.a (b) FROM stdin;\n1;\n2\n\\.\n\ncreate b;\n";
        assert_eq!(without_rows(dump), "\ncreate a;\n\n\n\n\n\ncreate b;\n");
    }
}
