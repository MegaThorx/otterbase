//! Turns arguments into jobs.

use std::path::Path;

use otterbase_core::{
    Connection, ConnectionParams,
    catalog::ObjectName,
    compare::{
        CompareSchemas, Copy, CopyTable, CopyTables, IfThere, OnMisfit, Other, RowChoice,
        SchemaPair, Snapshot, SyncOptions, SyncRows, TablePair, TakeSnapshot, Then, Wanted,
    },
    driver,
    transfer::{
        Backup, BackupFormat, Commit, Compression, Content, Control, CsvOptions, ExcelOptions,
        Export, ExportFormat, Generate, IfExists, Import, ImportMode, InsertOptions, Job,
        JsonOptions, JsonShape, Mapping, NewColumn, NewTable, OnError, Restore, RestoreErrors,
        RunSql, Source, Sql, Target, guess, is_archive, keep_json, match_columns,
        read::{Encoding, InputFormat, detect, sample},
        tidy_name,
    },
};

use super::{
    Failure,
    args::{
        BackupArgs, BackupKind, CompareArgs, CopyArgs, CsvArgs, ExportArgs, Format, GenerateArgs,
        IfTable, ImportArgs, OnConflict, OutputArgs, PartArgs, RestoreArgs, RunArgs, SnapshotArgs,
        SyncArgs,
    },
    tell,
};

/// `schema.table`, with quotes around names that hold a point. The schema is
/// empty if none is named, until [`settle`] or [`placed`] fills it in.
pub fn table(text: &str) -> Result<ObjectName, Failure> {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let part = parts.last_mut().expect("never empty");
        match c {
            '"' if quoted && chars.next_if_eq(&'"').is_some() => part.push('"'),
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(String::new()),
            c => part.push(c),
        }
    }
    let bad = quoted || parts.iter().any(String::is_empty);
    match &parts[..] {
        [name] if !bad => Ok(ObjectName::new("", name)),
        [schema, name] if !bad => Ok(ObjectName::new(schema, name)),
        _ => Err(Failure::usage(format!(
            "“{text}” isn't a table. Write it as schema.table."
        ))),
    }
}

/// The schema that is meant when nobody names one.
fn usual_schema(params: &ConnectionParams) -> Option<String> {
    driver::by_id(&params.driver)?.default_schema(params)
}

/// Where a schema is a database, a connection is about one of them. Without
/// this, a comparison would be about all others of the server as well.
fn own_database(params: &ConnectionParams) -> Option<String> {
    let driver = driver::by_id(&params.driver)?;
    let is_one = driver.shows_all_databases();
    is_one.then(|| driver.default_schema(params)).flatten()
}

fn place(table: &mut ObjectName, usual: Option<&str>) -> Result<(), Failure> {
    if table.schema.is_empty() {
        usual
            .ok_or_else(|| {
                Failure::usage(format!(
                    "In which database is “{0}”? Write it as database.{0}, or name the \
                     database of the connection.",
                    table.name
                ))
            })?
            .clone_into(&mut table.schema);
    }
    Ok(())
}

fn placed(text: &str, connection: &Connection) -> Result<ObjectName, Failure> {
    let mut table = table(text)?;
    let usual = usual_schema(&connection.profile().params);
    place(&mut table, usual.as_deref())?;
    Ok(table)
}

/// Fills in what depends on the server and wasn't said: the schema of tables
/// and snapshots, and the format of a backup. Without a connection, Postgres is meant.
pub fn settle(
    job: &mut Job,
    has_format: bool,
    params: Option<&ConnectionParams>,
) -> Result<(), Failure> {
    let usual = params.map_or_else(|| Some("public".into()), usual_schema);
    let tables: Vec<&mut ObjectName> = match job {
        Job::Export(export) => {
            let named = export.sources.iter_mut().filter_map(|source| match source {
                Source::Table { table, .. } => Some(table),
                Source::Query { .. } => None,
            });
            named.collect()
        }
        Job::Backup(backup) => {
            let tools = params
                .and_then(|params| driver::by_id(&params.driver))
                .and_then(|driver| driver.backup_tools());
            if let Some(tools) = tools
                && !has_format
                && !tools.terms().formats.contains(&backup.format)
            {
                backup.format = tools.terms().formats[0];
            }
            let lists = [
                &mut backup.tables,
                &mut backup.exclude_tables,
                &mut backup.exclude_rows,
            ];
            lists.into_iter().flatten().collect()
        }
        Job::Snapshot(snapshot) if snapshot.schemas.is_empty() => {
            snapshot.schemas.extend(params.and_then(own_database));
            Vec::new()
        }
        _ => Vec::new(),
    };
    for table in tables {
        place(table, usual.as_deref())?;
    }
    Ok(())
}

fn tables(texts: &[String]) -> Result<Vec<ObjectName>, Failure> {
    texts.iter().map(|text| table(text)).collect()
}

struct Destination {
    target: Target,
    format: ExportFormat,
    compression: Compression,
    if_exists: IfExists,
}

fn destination(args: &OutputArgs, insert: InsertOptions) -> Result<Destination, Failure> {
    let path = args
        .output
        .as_deref()
        .filter(|path| *path != Path::new("-"));
    let compression = path.map_or(Compression::None, Compression::of);
    let format = match (args.format, path) {
        (Some(format), _) => format,
        (None, Some(path)) => by_name(path, compression)?,
        (None, None) => Format::Csv,
    };
    let CsvArgs {
        delimiter,
        null,
        no_header,
    } = &args.csv;
    let csv = |usual| CsvOptions {
        delimiter: delimiter.unwrap_or(usual),
        header: !no_header,
        null: null.clone().unwrap_or_default(),
        ..CsvOptions::default()
    };
    let json = |shape| JsonOptions {
        shape,
        ..JsonOptions::default()
    };
    Ok(Destination {
        target: path.map_or(Target::Stdout, |path| Target::File(path.to_owned())),
        format: match format {
            Format::Csv => ExportFormat::Csv(csv(',')),
            Format::Tsv => ExportFormat::Csv(csv('\t')),
            Format::Json => ExportFormat::Json(json(JsonShape::Array)),
            Format::Jsonl => ExportFormat::Json(json(JsonShape::Lines)),
            Format::Sql => ExportFormat::Sql(insert),
            Format::Xlsx => ExportFormat::Excel(ExcelOptions {
                header: !no_header,
                ..ExcelOptions::default()
            }),
        },
        compression,
        if_exists: match args.overwrite {
            true => IfExists::Replace,
            false => IfExists::Fail,
        },
    })
}

fn by_name(path: &Path, compression: Compression) -> Result<Format, Failure> {
    let name = path.to_string_lossy().to_lowercase();
    let name = name.strip_suffix(compression.extension()).unwrap_or(&name);
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    Ok(match extension {
        "csv" | "txt" => Format::Csv,
        "tsv" | "tab" => Format::Tsv,
        "json" => Format::Json,
        "jsonl" | "ndjson" => Format::Jsonl,
        "sql" => Format::Sql,
        "xlsx" => Format::Xlsx,
        _ if path.exists() && !path.is_file() => Format::Csv,
        _ => {
            return Err(Failure::usage(
                "The name of the file doesn't say its format. Choose one with --format.",
            ));
        }
    })
}

pub fn run(args: &RunArgs) -> Result<Job, Failure> {
    let sql = match (&args.sql, &args.file) {
        (Some(sql), _) => sql.clone(),
        (None, Some(path)) if path == Path::new("-") => {
            std::io::read_to_string(std::io::stdin())
                .map_err(|error| Failure::file(format!("Standard input can't be read: {error}")))?
        }
        // Read once, so that what is checked is what runs.
        (None, Some(path)) => Sql::File(path.clone()).read()?,
        (None, None) => String::new(),
    };
    let to = destination(&args.output, InsertOptions::default())?;
    Ok(Job::RunSql(RunSql {
        sql: match (&args.connection.save_job, &args.file) {
            // A saved job reads the file when it runs.
            (Some(_), Some(path)) if path != Path::new("-") => Sql::File(absolute(path)?),
            _ => Sql::Text(sql),
        },
        format: to.format,
        target: to.target,
        if_exists: to.if_exists,
        transaction: args.transaction,
    }))
}

fn absolute(path: &Path) -> Result<std::path::PathBuf, Failure> {
    std::path::absolute(path).map_err(|error| Failure::file(error.to_string()))
}

pub fn export(args: &ExportArgs) -> Result<Job, Failure> {
    let insert = InsertOptions {
        rows_per_statement: args.batch.max(1),
        definitions: args.definitions,
        ..InsertOptions::default()
    };
    if !args.columns.is_empty() && args.tables.len() != 1 {
        return Err(Failure::usage("--columns needs a single table."));
    }
    let sources = match &args.query {
        Some(sql) => vec![Source::Query {
            sql: sql.clone(),
            name: "query".into(),
            table: None,
        }],
        None => {
            let source = |table| match Source::table(table) {
                Source::Table {
                    table,
                    filter,
                    sort,
                    ..
                } => Source::Table {
                    table,
                    columns: args.columns.clone(),
                    filter,
                    sort,
                },
                other => other,
            };
            tables(&args.tables)?.into_iter().map(source).collect()
        }
    };
    let to = destination(&args.output, insert)?;
    if args.definitions && !matches!(to.format, ExportFormat::Sql(_)) {
        return Err(Failure::usage("--definitions is only possible for SQL."));
    }
    Ok(Job::Export(Export {
        sources,
        format: to.format,
        compression: to.compression,
        target: to.target,
        if_exists: to.if_exists,
    }))
}

pub fn import(
    args: &ImportArgs,
    connection: &Connection,
    control: &Control,
) -> Result<Job, Failure> {
    let table = placed(&args.table, connection)?;
    let mut format = detect(&args.file)?;
    set_format(args, &mut format)?;
    let mut names = sample(&args.file, &format, 1000)?.columns;
    let details = match args.create {
        true => None,
        false => {
            let details = control.wait(connection.describe_table(&table).recv())?;
            let details = details.map_err(|_| Failure::cancelled())?;
            let details = details.map_err(|error| Failure::database(error.message))?;
            Some(details.ok_or_else(|| {
                Failure::usage(format!(
                    "There is no table {table}. With --create, it is created."
                ))
            })?)
        }
    };
    if let Some(details) = &details
        && keep_json(&mut format, &names, details)
    {
        names = sample(&args.file, &format, 1000)?.columns;
    }
    // All of it for a new table, so that the types fit every row.
    let limit = if args.create { u64::MAX } else { 10_000 };
    let guessed = guess(&args.file, &format, limit, control)?;
    let mut columns = Vec::new();
    for pair in &args.map {
        let (from, to) = pair.split_once('=').ok_or_else(|| {
            Failure::usage(format!("“{pair}” isn't a pair. Write --map FROM=TO."))
        })?;
        columns.push(Mapping {
            from: from.into(),
            to: to.into(),
        });
    }
    let mut create = None;
    if let Some(details) = &details {
        if columns.is_empty() {
            let known: Vec<_> = details.columns().into_iter().map(|c| c.name).collect();
            let found = match_columns(&names, &known);
            for (from, to) in names.iter().zip(found) {
                match to {
                    Some(to) => columns.push(Mapping {
                        from: from.clone(),
                        to,
                    }),
                    None => tell(format_args!("The table has no column for “{from}”.")),
                }
            }
            if columns.is_empty() {
                return Err(Failure::usage(
                    "No column of the file has a name that the table knows. Use --map.",
                ));
            }
        }
    } else {
        let mut new = NewTable {
            columns: Vec::new(),
            primary_key: args.primary_key.clone(),
            if_missing: false,
        };
        let mapped = !columns.is_empty();
        for column in &guessed.columns {
            let to = match columns.iter().find(|pair| pair.from == column.name) {
                Some(pair) => pair.to.clone(),
                None if mapped => continue,
                None => {
                    let to = tidy_name(&column.name);
                    columns.push(Mapping {
                        from: column.name.clone(),
                        to: to.clone(),
                    });
                    to
                }
            };
            let dialect = connection.dialect();
            let type_name = match new.primary_key.contains(&to) {
                true => dialect.key_type_for(column.kind),
                false => dialect.type_for(column.kind),
            };
            new.columns.push(NewColumn {
                name: to,
                type_name: type_name.into(),
            });
        }
        create = Some(new);
    }
    Ok(Job::Import(Import {
        file: match args.connection.save_job {
            Some(_) => absolute(&args.file)?,
            None => args.file.clone(),
        },
        format,
        values: guessed.values,
        table,
        create,
        columns,
        mode: match args.on_conflict {
            OnConflict::Fail => ImportMode::Insert,
            OnConflict::Skip => ImportMode::Skip,
            OnConflict::Update => ImportMode::Update {
                key: args.key.clone(),
            },
        },
        truncate: args.truncate,
        commit: match args.in_batches {
            true => Commit::EachBatch,
            false => Commit::AtEnd,
        },
        on_error: match args.skip_errors {
            true => OnError::Skip {
                limit: args.max_errors,
                rejects: args.rejects.clone(),
            },
            false => OnError::Stop,
        },
    }))
}

fn set_format(args: &ImportArgs, format: &mut InputFormat) -> Result<(), Failure> {
    let wrong = |option: &str, kind: &str| {
        Err(Failure::usage(format!(
            "{option} is only possible for {kind}."
        )))
    };
    if let Some(name) = &args.sheet {
        match format {
            InputFormat::Excel(excel) => excel.sheet = Some(name.clone()),
            _ => return wrong("--sheet", "Excel files"),
        }
    }
    if let Some(row) = &args.row {
        match format {
            InputFormat::Xml(xml) => xml.row = row.clone(),
            _ => return wrong("--row", "XML files"),
        }
    }
    if args.csv.no_header {
        match format {
            InputFormat::Csv(csv) => csv.header = false,
            InputFormat::Excel(excel) => excel.header = false,
            _ => return wrong("--no-header", "CSV and Excel files"),
        }
    }
    match format {
        InputFormat::Csv(csv) => {
            if let Some(delimiter) = args.csv.delimiter {
                csv.delimiter = delimiter;
            }
            if let Some(null) = &args.csv.null {
                csv.nulls = vec![null.clone()];
            }
            if let Some(name) = &args.encoding {
                csv.encoding = Encoding(name.clone());
            }
            Ok(())
        }
        _ if args.csv.delimiter.is_some() => wrong("--delimiter", "CSV files"),
        _ if args.csv.null.is_some() => wrong("--null", "CSV files"),
        _ if args.encoding.is_some() => wrong("--encoding", "CSV files"),
        _ => Ok(()),
    }
}

fn content(parts: &PartArgs) -> Content {
    match (parts.definitions_only, parts.rows_only) {
        (true, _) => Content::Definitions,
        (_, true) => Content::Rows,
        _ => Content::All,
    }
}

pub fn backup(args: &BackupArgs) -> Result<Job, Failure> {
    let is_sql = args
        .output
        .extension()
        .is_some_and(|extension| extension == "sql");
    let format = match args.format {
        None if is_sql => BackupFormat::Sql,
        None | Some(BackupKind::Custom) => BackupFormat::Custom,
        Some(BackupKind::Directory) => BackupFormat::Directory,
        Some(BackupKind::Tar) => BackupFormat::Tar,
        Some(BackupKind::Sql) => BackupFormat::Sql,
    };
    Ok(Job::Backup(Backup {
        format,
        if_exists: match args.overwrite {
            true => IfExists::Replace,
            false => IfExists::Fail,
        },
        schemas: args.schema.clone(),
        exclude_schemas: args.exclude_schema.clone(),
        tables: tables(&args.table)?,
        exclude_tables: tables(&args.exclude_table)?,
        exclude_rows: tables(&args.exclude_rows)?,
        content: content(&args.parts),
        owners: !args.parts.no_owner,
        privileges: !args.parts.no_privileges,
        inserts: args.inserts,
        clean: args.clean,
        create_database: args.create,
        compression: args.compress,
        jobs: args.parts.jobs,
        programs: args.parts.programs.clone(),
        ..Backup::new(args.output.clone())
    }))
}

pub fn restore(
    args: &RestoreArgs,
    connection: &Connection,
    control: &Control,
) -> Result<Job, Failure> {
    let tools = connection.driver().backup_tools();
    let takes_back = tools.is_none_or(|tools| tools.terms().takes_back);
    let mut items = (!args.items.is_empty()).then(|| args.items.clone());
    if !args.table.is_empty() && connection.driver().is_file() {
        let why = "A copy of a database can only be restored as a whole.";
        return Err(Failure::usage(why));
    }
    if !args.table.is_empty() {
        if !is_archive(&args.file)? {
            let why = "A backup made of SQL can only be restored as a whole.";
            return Err(Failure::usage(why));
        }
        let archive = super::contents(connection.driver(), args, control)?;
        let mut found = Vec::new();
        for table in &args.table {
            let table = placed(table, connection)?;
            let before = found.len();
            // Keys and indexes are named after the table by their owner only.
            found.extend(archive.items.iter().filter_map(|item| {
                let is_own = item.name == table.name
                    || item.name.split(' ').next() == Some(&table.name)
                        && matches!(
                            &*item.kind,
                            "CONSTRAINT" | "FK CONSTRAINT" | "DEFAULT" | "TRIGGER"
                        );
                (item.schema == table.schema && is_own).then_some(item.id)
            }));
            if found.len() == before {
                return Err(Failure::usage(format!("The backup has no table {table}.")));
            }
        }
        items = Some(found);
    }
    Ok(Job::Restore(Restore {
        items,
        content: content(&args.parts),
        clean: args.clean,
        owners: !args.parts.no_owner,
        privileges: !args.parts.no_privileges,
        on_error: match args.skip_errors {
            true => RestoreErrors::Skip,
            false if args.parts.jobs > 1 || !takes_back => RestoreErrors::Stop,
            false => RestoreErrors::TakeBack,
        },
        disable_triggers: args.disable_triggers,
        jobs: args.parts.jobs,
        programs: args.parts.programs.clone(),
        ..Restore::new(args.file.clone())
    }))
}

pub fn generate(
    args: &GenerateArgs,
    connection: &Connection,
    control: &Control,
) -> Result<Generate, Failure> {
    let table = placed(&args.table, connection)?;
    let (mut job, _) = Generate::propose(connection, &table, args.rows, control)?;
    job.seed = args.seed;
    job.truncate = args.truncate;
    Ok(job)
}

/// `HERE=THERE`, or one name for both.
fn both(text: &str) -> (&str, &str) {
    text.split_once('=').unwrap_or((text, text))
}

fn then(output: Option<&Path>, overwrite: bool, apply: bool) -> Result<Then, Failure> {
    Ok(match output {
        Some(path) => Then::Write {
            path: absolute(path)?,
            if_exists: if_exists(overwrite),
        },
        None if apply => Then::Run,
        None => Then::Report,
    })
}

fn if_exists(overwrite: bool) -> IfExists {
    match overwrite {
        true => IfExists::Replace,
        false => IfExists::Fail,
    }
}

const NO_SIDE: &str = "Name the connection to read from with --from.";

pub fn compare(
    args: &CompareArgs,
    connection: &Connection,
    from: Option<(Other, Connection)>,
) -> Result<Job, Failure> {
    let database = |connection: &Connection| own_database(&connection.profile().params);
    let (from, theirs) = match from {
        Some((other, from)) => (Some(other), database(&from)),
        None => (None, None),
    };
    let wanted = match (from, &args.snapshot, &args.script) {
        (_, Some(path), _) => Wanted::Snapshot(absolute(path)?),
        (_, _, Some(path)) => Wanted::Script(absolute(path)?),
        (Some(other), ..) => Wanted::Connection(other),
        _ => {
            return Err(Failure::usage(
                "Name what to compare with: --from, --snapshot, or --script.",
            ));
        }
    };
    let mut job = CompareSchemas::new(wanted);
    let pairs = args.schema.iter().map(|text| both(text));
    job.schemas = pairs
        .map(|(now, wanted)| SchemaPair::new(now, wanted))
        .collect();
    if let (true, Some(own)) = (job.schemas.is_empty(), database(connection)) {
        let theirs = match &job.wanted {
            Wanted::Snapshot(path) => match &Snapshot::read(path)?.catalog.schemas[..] {
                [only] => Some(only.name.clone()),
                _ => None,
            },
            _ => theirs,
        };
        let theirs = theirs.unwrap_or_else(|| own.clone());
        job.schemas = vec![SchemaPair::new(own, theirs)];
    }
    job.then = then(args.output.as_deref(), args.overwrite, args.apply)?;
    job.drops = args.drop;
    job.loses_data = args.lose_data;
    Ok(Job::CompareSchemas(job))
}

pub fn sync(
    args: &SyncArgs,
    connection: &Connection,
    from: Option<(Other, Connection)>,
) -> Result<Job, Failure> {
    let (other, from) = from.ok_or_else(|| Failure::usage(NO_SIDE))?;
    let mut tables = Vec::new();
    for text in &args.tables {
        let (now, wanted) = both(text);
        let pair = TablePair::new(placed(now, connection)?, placed(wanted, &from)?);
        tables.push(TablePair {
            key: args.key.clone(),
            without: args.without.clone(),
            ..pair
        });
    }
    Ok(Job::SyncRows(SyncRows {
        from: other,
        tables,
        choice: RowChoice {
            insert: !args.no_insert,
            update: !args.no_update,
            delete: args.delete,
            ..RowChoice::default()
        },
        options: SyncOptions {
            may_cascade: args.cascade,
            without_triggers: args.without_triggers,
        },
        then: then(args.output.as_deref(), args.overwrite, args.apply)?,
    }))
}

pub fn copy(
    args: &CopyArgs,
    connection: &Connection,
    from: Option<(Other, Connection)>,
) -> Result<Job, Failure> {
    let (other, from) = from.ok_or_else(|| Failure::usage(NO_SIDE))?;
    let mut types = Vec::new();
    for text in &args.types {
        let pair = text.split_once('=').ok_or_else(|| {
            Failure::usage(format!("“{text}” isn't a type. Write --type COLUMN=TYPE."))
        })?;
        types.push((pair.0.to_owned(), pair.1.to_owned()));
    }
    if !types.is_empty() && args.tables.len() != 1 {
        return Err(Failure::usage("--type needs a single table."));
    }
    let mut tables = Vec::new();
    for text in &args.tables {
        let (there, here) = both(text);
        let there = placed(there, &from)?;
        let mut here = match text.contains('=') {
            true => table(here)?,
            false => ObjectName::new("", there.name.clone()),
        };
        if here.schema.is_empty() {
            let known = usual_schema(&connection.profile().params);
            place(&mut here, args.to_schema.as_deref().or(known.as_deref()))?;
        }
        tables.push(CopyTable {
            types: types.clone(),
            without: args.without.clone(),
            ..CopyTable::new(there, here)
        });
    }
    let copy = CopyTables {
        if_there: match args.if_exists {
            IfTable::Fail => IfThere::Fail,
            IfTable::Append => IfThere::Append,
            IfTable::Empty => IfThere::Empty,
            IfTable::Replace => IfThere::Replace,
        },
        on_misfit: match args.skip_errors {
            true => OnMisfit::LeaveOut,
            false => OnMisfit::Fail,
        },
        indexes: !args.no_indexes,
        foreign_keys: !args.no_foreign_keys,
        comments: !args.no_comments,
        verify: !args.no_verify,
        ..CopyTables::new(tables)
    };
    Ok(Job::Copy(Copy::new(other, copy)))
}

pub fn snapshot(args: &SnapshotArgs) -> Result<Job, Failure> {
    Ok(Job::Snapshot(TakeSnapshot {
        path: absolute(&args.output)?,
        if_exists: if_exists(args.overwrite),
        schemas: args.schema.clone(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_tables() {
        assert_eq!(table("a").unwrap(), ObjectName::new("", "a"));
        assert_eq!(table("s.A b").unwrap(), ObjectName::new("s", "A b"));
        assert_eq!(
            table("\"a.b\".\"c\"\"\"").unwrap(),
            ObjectName::new("a.b", "c\"")
        );
        for bad in ["", ".", "a.", "a.b.c", "\"a"] {
            assert!(table(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_schema_nobody_names() {
        let place = |url: &str| {
            let params = otterbase_core::parse_url(url).unwrap().0;
            let mut backup = Backup::new("a".into());
            backup.tables = vec![table("a").unwrap(), table("s.b").unwrap()];
            let mut job = Job::Backup(backup);
            settle(&mut job, false, Some(&params)).ok()?;
            let Job::Backup(backup) = job else {
                unreachable!()
            };
            assert_eq!(backup.tables[1].schema, "s");
            Some((backup.tables[0].schema.clone(), backup.format))
        };
        let postgres = Some(("public".into(), BackupFormat::Custom));
        assert_eq!(place("postgres://h/shop"), postgres);
        assert_eq!(
            place("mysql://h/shop"),
            Some(("shop".into(), BackupFormat::Sql))
        );
        assert_eq!(place("mysql://h"), None);
    }

    #[test]
    fn formats_by_name() {
        let format = |name: &str| by_name(Path::new(name), Compression::of(Path::new(name)));
        assert_eq!(format("a.csv").ok(), Some(Format::Csv));
        assert_eq!(format("a.JSONL.gz").ok(), Some(Format::Jsonl));
        assert_eq!(format("a.sql.zst").ok(), Some(Format::Sql));
        assert!(format("a").is_err());
    }
}
