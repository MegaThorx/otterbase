//! Backups without any program: copies of the file, and scripts.

use std::path::Path;

use super::{
    copy::{Copy, Direction, open_backup},
    ddl::SqliteDdl,
    dialect::SqliteDialect,
    introspect::introspect,
};
use crate::{
    Connection, Dialect as _, Origin, QueryEvent, Request, ServerInfo, Session,
    catalog::{
        Catalog, Generated, Introspect, ObjectKind, ObjectName, Relation, RelationKind, Schemas,
    },
    data::{Format, OutputColumn, RowWriter, SqlTarget},
    ddl::{DdlWriter as _, Options},
    transfer::{
        Archive, ArchiveItem, Backup, BackupFormat, BackupTerms, BackupTools, Compression, Content,
        Control, JobError, Output, Program, Restore, Target,
    },
};

pub(super) struct SqliteTools;

const TERMS: BackupTerms = BackupTerms {
    dump: "Otterbase",
    restore: "Otterbase",
    formats: &[BackupFormat::Custom, BackupFormat::Sql],
    schemas: "schemas",
    owners: "",
    has_privileges: false,
    inserts: "",
    left_out: "",
    takes_back: true,
    runs_scripts: false,
    copies_file: true,
};

pub(crate) const START: &[u8] = b"SQLite format 3\0";

impl BackupTools for SqliteTools {
    fn terms(&self) -> BackupTerms {
        TERMS
    }

    fn find(&self, _: u32, _: Option<&Path>) -> Result<Program, JobError> {
        let path = std::env::current_exe().unwrap_or_else(|_| "otterbase".into());
        Ok(Program {
            path,
            version: rusqlite::version().to_owned(),
            major: 3,
        })
    }

    fn find_for(&self, server: &ServerInfo, folder: Option<&Path>) -> Result<Program, JobError> {
        self.find(server.major, folder)
    }

    fn backup(
        &self,
        job: &Backup,
        connection: &Connection,
        control: &Control,
    ) -> Result<u64, JobError> {
        match job.format {
            BackupFormat::Sql => script(job, connection, control),
            _ => copy(job, connection, control),
        }
    }

    fn contents(&self, file: &Path, _: Option<&Path>, _: &Control) -> Result<Archive, JobError> {
        let path = text(file)?;
        let backup = open_backup(&path)?;
        let read = || {
            let mut statement = backup.prepare(
                "select type, name from sqlite_schema where name not like 'sqlite\\_%' escape '\\' \
                 order by type <> 'table', type, name",
            )?;
            let items = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            items.collect::<Result<Vec<_>, rusqlite::Error>>()
        };
        let items = read().map_err(super::error::query_error)?;
        let items = items
            .into_iter()
            .zip(1..)
            .map(|((kind, name), id)| ArchiveItem {
                id,
                kind: kind.to_uppercase(),
                schema: String::new(),
                name,
                owner: String::new(),
            });
        Ok(Archive {
            about: Vec::new(),
            items: items.collect(),
            restored_by: Some(restoring(path).write()),
        })
    }

    fn restore(
        &self,
        job: &Restore,
        connection: &Connection,
        control: &Control,
    ) -> Result<Vec<String>, JobError> {
        if job.items.is_some() || job.content != Content::All {
            return Err(JobError::invalid(
                "A copy of a database can only be restored as a whole.",
            ));
        }
        let session = open(connection, control)?;
        if !job.clean {
            let used =
                control.wait(session.fetch("select 1 from main.sqlite_schema limit 1"))??;
            if used.iter().next().is_some() {
                return Err(JobError::invalid(
                    "The database isn't empty, and a copy takes the place of everything in it. \
                     Nothing was changed. With --clean, it is replaced.",
                ));
            }
        }
        let sql = restoring(text(&job.file)?).write();
        control.wait(session.fetch(&sql))??;
        Ok(Vec::new())
    }
}

fn restoring(file: String) -> Copy {
    Copy {
        direction: Direction::Restore,
        schema: "main".into(),
        file,
    }
}

/// Whether a file starts like a database.
pub(super) fn is_database(start: &[u8]) -> bool {
    start.starts_with(START)
}

fn text(path: &Path) -> Result<String, JobError> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let text = path.to_str().map(str::to_owned);
    text.ok_or_else(|| JobError::invalid("The name of the file isn't valid text."))
}

fn open(connection: &Connection, control: &Control) -> Result<Session, JobError> {
    let session = control.wait(connection.open_session().recv())?;
    Ok(session.map_err(|_| closed())??)
}

fn closed() -> JobError {
    JobError::new(
        crate::transfer::ErrorKind::Connection,
        "The connection was closed.",
    )
}

/// The only schema that is asked for.
fn schema_of(job: &Backup) -> Result<&str, JobError> {
    match &job.schemas[..] {
        [] => Ok("main"),
        [schema] => Ok(schema),
        _ => Err(JobError::invalid(
            "Every attached database is a file of its own, so back them up one by one.",
        )),
    }
}

fn copy(job: &Backup, connection: &Connection, control: &Control) -> Result<u64, JobError> {
    let is_whole = job.tables.is_empty()
        && job.exclude_tables.is_empty()
        && job.exclude_rows.is_empty()
        && job.exclude_schemas.is_empty()
        && job.content == Content::All;
    if !is_whole {
        return Err(JobError::invalid(
            "A copy of the database has everything. For parts of it, choose the SQL script.",
        ));
    }
    if Compression::of(&job.target) != Compression::None || job.compression.is_some_and(|l| l > 0) {
        return Err(JobError::invalid(
            "A copy of the database isn't compressed. Choose a name without .gz or .zst.",
        ));
    }
    let session = open(connection, control)?;
    // It gets its name once it is complete.
    let output = Output::create(
        &Target::File(job.target.clone()),
        job.if_exists,
        Compression::None,
    )?;
    let Some(written) = output.temporary() else {
        return Err(JobError::invalid(
            "A copy of the database can only be written to a file.",
        ));
    };
    let copy = Copy {
        direction: Direction::Backup,
        schema: schema_of(job)?.to_owned(),
        file: text(written)?,
    };
    control.wait(session.fetch(&copy.write()))??;
    let size = std::fs::metadata(written).map_or(0, |found| found.len());
    output.commit()?;
    Ok(size)
}

const HEAD: &str = "\
-- Written by Otterbase for SQLite.
pragma foreign_keys = off;
begin;
";

fn script(job: &Backup, connection: &Connection, control: &Control) -> Result<u64, JobError> {
    let session = open(connection, control)?;
    let run = |sql: &str| control.wait(session.fetch(sql));
    // Everything from one moment.
    run("begin")??;
    let schemas = match (&job.schemas[..], &job.tables[..]) {
        ([], []) => vec!["main".to_owned()],
        ([], tables) => {
            let mut names: Vec<_> = tables.iter().map(|table| table.schema.clone()).collect();
            names.sort_unstable();
            names.dedup();
            names
        }
        (schemas, _) => schemas.to_vec(),
    };
    let [schema] = &schemas[..] else {
        return Err(JobError::invalid(
            "Every attached database is a file of its own, so back them up one by one.",
        ));
    };
    let what = Introspect {
        schemas: Schemas::Named(vec![schema.clone()]),
        definitions: true,
        ..Introspect::default()
    };
    let mut catalog = control.wait(introspect(&session, &what))??;
    let Some(found) = catalog.schemas.pop() else {
        return Err(JobError::invalid(format!("There is no schema {schema}.")));
    };
    let has = |list: &[ObjectName], name: &str| {
        let mut list = list.iter();
        list.any(|table| table.name.eq_ignore_ascii_case(name) && table.schema == *schema)
    };
    let mut found = crate::catalog::Schema::clone(&found);
    if let Some(missing) = job.tables.iter().find(|table| {
        let mut relations = found.relations.iter();
        !relations.any(|relation| relation.name.eq_ignore_ascii_case(&table.name))
    }) {
        return Err(JobError::invalid(format!("There is no table {missing}.")));
    }
    found.relations.retain(|relation| {
        relation.extension.is_none()
            && (job.tables.is_empty() || has(&job.tables, &relation.name))
            && !has(&job.exclude_tables, &relation.name)
    });
    let relations = found.relations.clone();
    // The script is for the file it runs in, whatever this one is called here.
    found.name = "main".into();
    let catalog = Catalog {
        schemas: vec![std::sync::Arc::new(found)],
        server: None,
    };

    let mut output = Output::create(
        &Target::File(job.target.clone()),
        job.if_exists,
        Compression::of(&job.target),
    )?;
    let mut out = String::from(HEAD);
    let ddl = &SqliteDdl;
    let steps = ddl
        .create_all(
            &catalog,
            Options {
                owners: false,
                privileges: false,
                comments: true,
            },
        )
        .steps;
    let has_definitions = job.content != Content::Rows;
    if has_definitions && job.clean {
        for relation in relations.iter().rev() {
            let kind = match relation.kind {
                RelationKind::View => "view",
                _ => "table",
            };
            let name = SqliteDialect.quote_identifier(&relation.name);
            out.push_str(&format!("drop {kind} if exists {name};\n"));
        }
    }
    let is_table = |kind| kind == ObjectKind::Relation(RelationKind::Table);
    let write = |wanted: fn(bool) -> bool, out: &mut String| {
        for step in steps
            .iter()
            .filter(|step| wanted(is_table(step.object.kind)))
        {
            out.push_str(step.sql.trim_end().trim_end_matches(';'));
            out.push_str(";\n");
        }
    };
    if has_definitions {
        write(|is_table| is_table, &mut out);
    }
    output.write(out.as_bytes())?;
    if job.content != Content::Definitions {
        let mut writer = Rows {
            session: &session,
            control,
            output: &mut output,
            done: 0,
            // An index over another table finds its rows by their number.
            keeps_numbers: relations.iter().any(|relation| {
                let source = relation.source.as_deref().unwrap_or_default();
                relation.access_method.is_some() && content_of(source).is_some()
            }),
        };
        for relation in &relations {
            if relation.kind == RelationKind::Table && !has(&job.exclude_rows, &relation.name) {
                writer.table(schema, relation)?;
            }
        }
        writer.numbers(schema, &relations)?;
    }
    let mut out = String::new();
    if has_definitions {
        write(|is_table| !is_table, &mut out);
    }
    if has_definitions && job.tables.is_empty() {
        for pragma in ["application_id", "user_version"] {
            let schema = SqliteDialect.quote_identifier(schema);
            let found = run(&format!("pragma {schema}.{pragma}"))??;
            let value = found.iter().next().and_then(|row| row.string(0));
            if let Some(value) = value.filter(|value| value != "0") {
                out.push_str(&format!("pragma {pragma} = {value};\n"));
            }
        }
    }
    out.push_str("commit;\n");
    output.write(out.as_bytes())?;
    run("rollback")??;
    output.commit()
}

/// What an FTS table was told about where its text is: nothing, nowhere
/// (`""`), or in another table.
fn content_of(source: &str) -> Option<String> {
    use crate::dialect::{TokenKind, tokens};
    let words: Vec<&str> = tokens(source, &super::dialect::RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| &source[token.range])
        .collect();
    let at = words
        .windows(2)
        .position(|pair| pair[0].eq_ignore_ascii_case("content") && pair[1] == "=")?;
    words.get(at + 2).map(|name| super::dialect::unquoted(name))
}

struct Rows<'a> {
    session: &'a Session,
    control: &'a Control,
    output: &'a mut Output,
    done: u64,
    keeps_numbers: bool,
}

impl Rows<'_> {
    fn table(&mut self, schema: &str, relation: &Relation) -> Result<(), JobError> {
        let name = SqliteDialect.quote_identifier(&relation.name);
        self.control
            .progress(|progress| progress.step = relation.name.clone());
        let source = relation.source.as_deref().unwrap_or_default();
        let is_virtual = relation.access_method.is_some();
        let content = content_of(source).filter(|_| is_virtual);
        match content.as_deref() {
            None => {}
            Some("") => {
                let note = format!(
                    "{} doesn't keep its text, so its rows can't be in a script.",
                    relation.name
                );
                self.output.write(format!("-- {note}\n").as_bytes())?;
                self.control.line(note);
                return Ok(());
            }
            Some(_) => {
                let rebuild = format!("insert into {name} ({name}) values ('rebuild');\n");
                return self.output.write(rebuild.as_bytes());
            }
        }
        let columns = relation.columns.iter().filter(|column| {
            !matches!(
                column.generated,
                Generated::Stored(_) | Generated::Virtual(_)
            )
        });
        let mut names: Vec<_> = columns.map(|column| column.name.clone()).collect();
        let is_taken = names.iter().any(|name| name.eq_ignore_ascii_case("rowid"));
        let has_number = !is_taken && self.has_number(schema, relation)?;
        // Else it is one of the columns already.
        let is_hidden = has_number && !has_integer_key(relation);
        if is_hidden && (self.keeps_numbers || is_virtual) {
            names.insert(0, "rowid".into());
        }
        let quoted: Vec<_> = names
            .iter()
            .map(|name| SqliteDialect.quote_identifier(name))
            .collect();
        let sql = format!(
            "select {} from {}{}",
            quoted.join(", "),
            SqliteDialect.qualified_name(schema, &relation.name),
            if has_number { " order by rowid" } else { "" }
        );
        let query = self.session.run(Request {
            sql,
            origin: Origin::App,
            page: usize::MAX,
            begin: None,
        });
        let columns: Vec<_> = names
            .into_iter()
            .map(|name| OutputColumn {
                name,
                ..OutputColumn::default()
            })
            .collect();
        let format = Format::Insert {
            table: SqlTarget::new(ObjectName::new("", &relation.name)),
            rows_per_statement: 100,
        };
        let mut writer = RowWriter::new(format, &columns, &SqliteDialect);
        let mut out = String::new();
        loop {
            match self.control.wait(query.events().recv())? {
                Ok(QueryEvent::Rows(batch)) => {
                    for row in 0..batch.rows() {
                        let cells: Vec<_> =
                            (0..columns.len()).map(|ix| batch.value(row, ix)).collect();
                        writer.row(&mut out, &cells);
                    }
                    self.output.write(out.as_bytes())?;
                    out.clear();
                    self.done += batch.rows() as u64;
                    let done = self.done;
                    self.control.progress(|progress| progress.rows = done);
                }
                Ok(QueryEvent::Failed(error)) => return Err(error.into()),
                Ok(QueryEvent::Finished { .. }) => break,
                Ok(_) => {}
                Err(_) => return Err(closed()),
            }
        }
        writer.finish(&mut out);
        self.output.write(out.as_bytes())
    }

    fn has_number(&self, schema: &str, relation: &Relation) -> Result<bool, JobError> {
        let table = SqliteDialect.qualified_name(schema, &relation.name);
        let sql = format!("select rowid from {table} limit 0");
        Ok(self.control.wait(self.session.fetch(&sql))?.is_ok())
    }

    /// Lets the keys that never come again go on where they were.
    fn numbers(&mut self, schema: &str, relations: &[Relation]) -> Result<(), JobError> {
        let list = SqliteDialect.qualified_name(schema, "sqlite_sequence");
        let found = self
            .control
            .wait(self.session.fetch(&format!("select name, seq from {list}")))?;
        // Without such a key there is no such table.
        let Ok(found) = found else { return Ok(()) };
        let mut out = String::new();
        for row in found.iter() {
            let (Some(name), Some(last)) = (row.string(0), row.string(1)) else {
                continue;
            };
            let is_wanted = relations.iter().any(|relation| relation.name == name);
            if is_wanted && last.parse::<i64>().is_ok() {
                let name = SqliteDialect.quote_literal(&name);
                out.push_str(&format!(
                    "delete from sqlite_sequence where name = {name};\n\
                     insert into sqlite_sequence (name, seq) values ({name}, {last});\n"
                ));
            }
        }
        self.output.write(out.as_bytes())
    }
}

/// Whether a column is the number of the row.
fn has_integer_key(relation: &Relation) -> bool {
    let Some(key) = relation.primary_key() else {
        return false;
    };
    let [name] = &key.columns[..] else {
        return false;
    };
    let column = relation.column(name);
    column.is_some_and(|column| column.type_name.eq_ignore_ascii_case("integer"))
}
