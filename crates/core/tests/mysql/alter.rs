//! Turns one database into another, on both servers, and looks whether it came
//! out right.
//!
//! `fixtures/alter_mysql.sql` has pairs of definitions. Each is run in both
//! directions, from nothing, and to nothing. OTTERBASE_ALTER_CASE runs only
//! the cases whose name contains it, and shows their scripts.

use otterbase_core::{
    Connection, Session,
    catalog::*,
    ddl::{Change, ChangeOptions, DdlWriter, Plan, Renames, Warning},
};

use crate::{
    Server,
    common::{catalogs::differences, fetch, run},
    each,
};

const CASES: &str = include_str!("../fixtures/alter_mysql.sql");

#[derive(Default, Clone)]
pub struct Case {
    pub name: String,
    /// `mysql` or `maria`.
    pub only: Option<String>,
    pub both: String,
    pub from: String,
    pub to: String,
    pub renames: Renames,
    /// Queries that give the same before and after, or what is behind `=>`.
    pub checks: Vec<(String, Option<String>)>,
    pub has: Vec<String>,
    pub lacks: Vec<String>,
    pub warns: Vec<String>,
    pub steps: Option<usize>,
    /// The other direction can't work.
    pub one_way: bool,
}

impl Case {
    /// The same in another database.
    pub fn moved(mut self, from: &str, to: &str) -> Self {
        let change = |name: &mut ObjectName| {
            if name.schema == from {
                name.schema = to.to_owned();
            }
        };
        for (old, new) in &mut self.renames.objects {
            change(&mut old.name);
            change(new);
        }
        for (table, _, _) in &mut self.renames.columns {
            change(table);
        }
        for sql in [&mut self.both, &mut self.from, &mut self.to] {
            *sql = sql.replace(&format!("{from}."), &format!("{to}."));
        }
        self
    }
}

pub fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for text in CASES.split("\n--- ").skip(1) {
        let mut case = Case::default();
        let mut part = "";
        for (ix, line) in text.lines().enumerate() {
            if ix == 0 {
                case.name = line.to_owned();
                continue;
            }
            let Some(rest) = line.strip_prefix("-- ") else {
                let target = match part {
                    "from" => &mut case.from,
                    "to" => &mut case.to,
                    _ => &mut case.both,
                };
                *target += line;
                target.push('\n');
                continue;
            };
            let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
            match word {
                "both" | "from" | "to" => part = word,
                "only" => case.only = Some(rest.to_owned()),
                "has" => case.has.push(rest.to_owned()),
                "lacks" => case.lacks.push(rest.to_owned()),
                "warns" => case.warns.push(rest.to_owned()),
                "steps" => case.steps = rest.parse().ok(),
                "one-way" => case.one_way = true,
                "check" => {
                    let (sql, value) = match rest.split_once(" => ") {
                        Some((sql, value)) => (sql, Some(value.to_owned())),
                        None => (rest, None),
                    };
                    case.checks.push((sql.to_owned(), value));
                }
                "rename" => rename(&mut case.renames, rest),
                other => panic!("{other} in {}", case.name),
            }
        }
        cases.push(case);
    }
    cases
}

/// `kind|name|new name`, or `column|table|old|new`.
fn rename(renames: &mut Renames, line: &str) {
    let parts: Vec<&str> = line.split('|').collect();
    let name = |text: &str| {
        let (schema, name) = text.split_once('.').unwrap();
        ObjectName::new(schema, name)
    };
    let kind = match parts[0] {
        "table" => ObjectKind::Relation(RelationKind::Table),
        "view" => ObjectKind::Relation(RelationKind::View),
        "sequence" => ObjectKind::Sequence,
        "event" => ObjectKind::Event,
        "function" => ObjectKind::Routine(RoutineKind::Function),
        "column" => {
            let column = (name(parts[1]), parts[2].into(), parts[3].into());
            renames.columns.push(column);
            return;
        }
        other => panic!("{other}"),
    };
    let mut object = ObjectRef::new(kind, name(parts[1]));
    object.detail = parts.get(3).map(|detail| (*detail).to_owned());
    renames.objects.push((object, name(parts[2])));
}

/// The same renames for the way back.
pub fn reversed(renames: &Renames) -> Renames {
    let find = |name: &ObjectName| {
        let mut objects = renames.objects.iter();
        let found = objects.find(|(old, _)| old.name == *name);
        found.map_or_else(|| name.clone(), |(_, new)| new.clone())
    };
    let objects = renames.objects.iter().map(|(old, new)| {
        let mut object = old.clone();
        object.name = new.clone();
        (object, old.name.clone())
    });
    let columns = renames.columns.iter();
    let columns = columns.map(|(table, old, new)| (find(table), new.clone(), old.clone()));
    Renames {
        objects: objects.collect(),
        columns: columns.collect(),
        labels: Vec::new(),
    }
}

pub struct Bench<'a> {
    pub session: &'a Session,
    pub connection: Connection,
    pub ddl: &'static dyn DdlWriter,
    pub major: u32,
    /// The database it all happens in.
    schema: &'static str,
}

impl<'a> Bench<'a> {
    pub fn new(server: &'a Server, schema: &'static str) -> Self {
        let connection = server.open(|profile| profile.params.database.clear());
        let info = server.session.server();
        Self {
            ddl: connection.dialect().ddl_for(info).unwrap(),
            major: info.major,
            session: &server.session,
            schema,
            connection,
        }
    }

    pub fn fill(&self, sql: &str) -> Result<(), String> {
        let schema = self.schema;
        run(
            self.session,
            &format!(
                "set @bench_mode = @@session.sql_mode; \
                 drop database if exists {schema}; create database {schema} \
                 collate utf8mb4_general_ci; use {schema}"
            ),
        );
        // The default is the server's, which another test changes for a moment.
        let (default, own) = ("set sql_mode = default", "set sql_mode = @bench_mode");
        let result = fetch(self.session, &sql.replace(default, own)).map(|_| ());
        run(self.session, own);
        result.map_err(|error| format!("{error}\n{sql}"))
    }

    pub fn read(&self) -> Catalog {
        let what = Introspect {
            schemas: Schemas::Named(vec![self.schema.into()]),
            server_objects: true,
            definitions: true,
            only: None,
            dependents: false,
            mentions: false,
        };
        let read = self.connection.introspect(what);
        let mut catalog = read.recv_blocking().unwrap().unwrap();
        // Those of tests that run at the same time come and go.
        catalog.schemas.retain(|schema| schema.name == self.schema);
        catalog
    }

    pub fn plan(&self, from: &Catalog, to: &Catalog, renames: &Renames) -> Plan {
        let options = ChangeOptions {
            major: self.major,
            ..ChangeOptions::default()
        };
        self.ddl
            .alter(Change {
                from,
                to,
                renames,
                options: &options,
            })
            .unwrap()
    }

    /// Runs a plan, and has the server refuse whatever takes more than the plan
    /// says.
    pub fn play(&self, plan: &Plan) -> Result<(), String> {
        // Like the app, which has no database of its own here.
        let mut created = Vec::new();
        for step in &plan.steps {
            assert!(step.alone, "nothing can be taken back");
            let around = self.ddl.around(&step.step);
            if let Some((before, _)) = around {
                run(self.session, before);
            }
            let mut sql = step.step.sql.clone();
            let copies = step.warnings.iter().find_map(|warning| match warning {
                Warning::Copies { blocks } => Some((true, *blocks)),
                Warning::BlocksWrites => Some((false, true)),
                _ => None,
            });
            let demand = match copies {
                None => "ALGORITHM=INPLACE, LOCK=NONE, ",
                Some((true, false)) => "LOCK=NONE, ",
                Some((false, _)) => "ALGORITHM=INPLACE, ",
                Some((true, true)) => "",
            };
            if sql.starts_with("CREATE TABLE") {
                created.push(step.step.object.clone());
            }
            // MariaDB takes nothing along with this, and it is quick by itself.
            // Nor does it matter for a table without rows.
            let is_special = sql.contains(" ADD PARTITION (") || sql.ends_with(" ENABLE KEYS");
            if let Some(rest) = sql.strip_prefix("ALTER TABLE ")
                && !is_special
                && !created.contains(&step.step.object)
            {
                let end = end_of_name(rest);
                sql = format!("ALTER TABLE {} {demand}{}", &rest[..end], &rest[end..]);
            }
            if let Err(error) = fetch(self.session, &sql) {
                return Err(format!("{error}\n{sql}"));
            }
            if let Some((_, after)) = around {
                run(self.session, after);
            }
        }
        Ok(())
    }
}

impl Drop for Bench<'_> {
    fn drop(&mut self) {
        let sql = format!("drop database if exists {}", self.schema);
        let _ = fetch(self.connection.metadata(), &sql);
    }
}

/// Behind `` `schema`.`name` ``.
fn end_of_name(sql: &str) -> usize {
    let mut quoted = false;
    for (at, c) in sql.char_indices() {
        match c {
            '`' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => return at,
            _ => {}
        }
    }
    sql.len()
}

pub fn try_pair(
    bench: &Bench<'_>,
    from: &str,
    to: &str,
    renames: &Renames,
    case: Option<&Case>,
) -> Result<Plan, String> {
    bench.fill(to)?;
    let target = bench.read();
    bench.fill(from)?;
    let before = bench.read();
    let checks = case.map_or(&[][..], |case| &case.checks);
    let answer = |sql: &str| -> Result<String, String> {
        let rows = fetch(bench.session, sql).map_err(|error| format!("{error}\n{sql}"))?;
        let count = rows.columns().len();
        let rows = rows.iter().map(|row| {
            let cells = (0..count).map(|ix| row.get(ix).unwrap_or("null").to_owned());
            cells.collect::<Vec<_>>().join(",")
        });
        Ok(rows.collect::<Vec<_>>().join(";"))
    };
    let mut expected = Vec::new();
    for (sql, value) in checks {
        expected.push(match value {
            Some(value) => value.clone(),
            None => answer(sql)?,
        });
    }
    let plan = bench.plan(&before, &target, renames);
    let script = plan.to_string();
    let wrong = |what: String| Err(format!("{what}\n\nin\n{script}"));
    let split = bench.connection.dialect().split(&script).len();
    if split != plan.steps.len() {
        return wrong(format!(
            "{} steps, but {split} in the text",
            plan.steps.len()
        ));
    }
    if let Err(error) = bench.play(&plan) {
        return wrong(error);
    }
    let after = bench.read();
    let different = differences(&target, &after);
    if !different.is_empty() {
        return wrong(different.join("\n"));
    }
    let again = bench.plan(&after, &target, &Renames::default());
    if !again.is_empty() {
        return wrong(format!("Comparing again gives\n{again}"));
    }
    for ((sql, _), expected) in checks.iter().zip(expected) {
        let is = answer(sql)?;
        if is != expected {
            return wrong(format!("{sql} gives {is} instead of {expected}"));
        }
    }
    Ok(plan)
}

#[test]
fn one_definition_becomes_another() {
    let only = std::env::var("OTTERBASE_ALTER_CASE").ok();
    let failures = std::cell::RefCell::new(Vec::new());
    each("alter_cases", |server| {
        let bench = Bench::new(server, "otter_alter");
        let own = if server.is_maria { "maria" } else { "mysql" };
        let setting = "select @@global.innodb_file_per_table";
        let rows = fetch(&server.session, setting).unwrap();
        let has_files = rows.iter().next().unwrap().get(0) == Some("1");
        for case in cases() {
            // Partitions need a file of their own.
            if !has_files && case.name.contains("partition") {
                eprintln!("SKIPPED: {}, as innodb_file_per_table is off", case.name);
                continue;
            }
            let is_other = case.only.as_ref().is_some_and(|only| only != own);
            if is_other || only.as_ref().is_some_and(|only| !case.name.contains(only)) {
                continue;
            }
            failures
                .borrow_mut()
                .extend(run_case(&bench, &case, own, only.is_some()));
        }
    });
    let failures = failures.into_inner();
    let count = failures.len();
    assert!(
        failures.is_empty(),
        "{}\n\n{count} failed",
        failures.join("\n\n=== ")
    );
}

fn run_case(bench: &Bench<'_>, case: &Case, server: &str, shows: bool) -> Vec<String> {
    let mut failures = Vec::new();
    let from = format!("{}{}", case.both, case.from);
    let to = format!("{}{}", case.both, case.to);
    let back = reversed(&case.renames);
    let nothing = Renames::default();
    let mut ways = vec![("there", &from, &to, &case.renames, Some(case))];
    if !case.one_way {
        ways.push(("back", &to, &from, &back, None));
    }
    let empty = String::new();
    ways.push(("made", &empty, &to, &nothing, None));
    ways.push(("removed", &to, &empty, &nothing, None));
    for (way, from, to, renames, checks) in ways {
        let name = format!("{} ({way}, {server})", case.name);
        let plan = match try_pair(bench, from, to, renames, checks) {
            Ok(plan) => plan,
            Err(error) => {
                failures.push(format!("{name}\n{error}"));
                continue;
            }
        };
        let script = plan.to_string();
        if shows {
            println!("=== {name}\n{script}");
        }
        if checks.is_none() {
            continue;
        }
        let mut wrong = |what: String| failures.push(format!("{name}\n{what}\n{script}"));
        for text in case.has.iter().filter(|text| !script.contains(*text)) {
            wrong(format!("lacks {text}"));
        }
        for text in case.lacks.iter().filter(|text| script.contains(*text)) {
            wrong(format!("has {text}"));
        }
        let warnings: Vec<String> = plan
            .steps
            .iter()
            .flat_map(|step| step.warnings.iter().map(ToString::to_string))
            .collect();
        for text in &case.warns {
            if !warnings.iter().any(|warning| warning.contains(text)) {
                wrong(format!("doesn't warn: {text}\n{warnings:?}"));
            }
        }
        if case.steps.is_some_and(|steps| steps != plan.steps.len()) {
            wrong(format!("has {} steps", plan.steps.len()));
        }
    }
    failures
}
