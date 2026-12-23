//! Turns one database into another, on real servers, and looks whether it
//! came out right.
//!
//! `fixtures/alter.sql` has pairs of definitions. Each is run in both
//! directions, from nothing, and to nothing. OTTERBASE_ALTER_CASE runs only
//! the cases whose name contains it, and shows their scripts.

#[path = "../common/mod.rs"]
mod common;
mod random;

use common::{
    catalogs::{comparable, differences, everything, writer},
    fetch, open_url, own_servers, run,
};
use otterbase_core::{
    Connection, Core, Session,
    catalog::*,
    ddl::{Change, ChangeOptions, Plan, Renames, Warning},
};

const CASES: &str = include_str!("../fixtures/alter.sql");

struct Server {
    _core: Core,
    admin: Connection,
    major: u32,
    names: [String; 2],
    databases: Vec<(Connection, Session)>,
}

impl Server {
    fn new(url: &str, prefix: &str) -> Self {
        let (core, admin) = open_url(url, |_| {});
        let names = ["a", "b"].map(|end| format!("otterbase_{prefix}_{end}"));
        let mut databases = Vec::new();
        for name in &names {
            let sql = format!("drop database if exists {name} with (force)");
            run(admin.metadata(), &sql);
            let sql = format!("create database {name} template template0");
            run(admin.metadata(), &sql);
            let mut profile = admin.profile().clone();
            profile.params.database.clone_from(name);
            let (_, credentials) = otterbase_core::parse_url(url).unwrap();
            let connection = core.open(&profile, credentials);
            let connection = connection.recv_blocking().unwrap().unwrap();
            let session = connection.open_session().recv_blocking().unwrap().unwrap();
            run(&session, "set client_min_messages = warning");
            databases.push((connection, session));
        }
        Self {
            major: admin.server().major,
            _core: core,
            admin,
            names,
            databases,
        }
    }

    /// Empties a database and runs a script in it.
    fn fill(&self, which: usize, sql: &str) -> Result<(), String> {
        let (_, session) = &self.databases[which];
        run(
            session,
            "do $$ declare s name; begin
               for s in select nspname from pg_namespace
                        where nspname !~ '^pg_' and nspname <> 'information_schema' loop
                 execute format('drop schema %I cascade', s);
               end loop;
               for s in select pubname from pg_publication loop
                 execute format('drop publication %I', s);
               end loop;
             end $$; create schema public",
        );
        fetch(session, sql).map_err(|error| format!("{error}\n{sql}"))?;
        Ok(())
    }

    fn read(&self, which: usize) -> Catalog {
        everything(&self.databases[which].0)
    }

    fn plan(&self, from: &Catalog, to: &Catalog, renames: &Renames) -> Plan {
        let options = ChangeOptions {
            major: self.major,
            ..ChangeOptions::default()
        };
        self.plan_with(from, to, renames, &options)
    }

    fn plan_with(
        &self,
        from: &Catalog,
        to: &Catalog,
        renames: &Renames,
        options: &ChangeOptions,
    ) -> Plan {
        writer(&self.admin)
            .alter(Change {
                from,
                to,
                renames,
                options,
            })
            .unwrap()
    }

    /// Runs a plan the way it is meant to.
    fn play(&self, which: usize, plan: &Plan) -> Result<(), String> {
        let (_, session) = &self.databases[which];
        for group in plan.transactions() {
            let steps = &plan.steps[group];
            let alone = steps.iter().any(|step| step.alone);
            if !alone {
                run(session, "begin");
            }
            for step in steps {
                if let Err(error) = fetch(session, &step.step.sql) {
                    let _ = fetch(session, "rollback");
                    return Err(format!("{error}\n{}", step.step.sql));
                }
            }
            if !alone {
                run(session, "commit");
            }
        }
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.databases.clear();
        for name in &self.names {
            let sql = format!("drop database if exists {name} with (force)");
            let _ = fetch(self.admin.metadata(), &sql);
        }
    }
}

/// Without the order of columns, which can't be changed.
fn unordered(catalog: &Catalog) -> Catalog {
    let mut schemas = comparable(catalog);
    for schema in &mut schemas {
        for relation in &mut schema.relations {
            if !matches!(
                relation.kind,
                RelationKind::View | RelationKind::MaterializedView
            ) {
                relation.columns.sort_by(|a, b| a.name.cmp(&b.name));
                relation.columns.iter_mut().for_each(|c| c.number = 0);
            }
        }
        for data_type in &mut schema.types {
            data_type.fields.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }
    Catalog {
        schemas: schemas.into_iter().map(Into::into).collect(),
        server: catalog.server.clone(),
    }
}

#[derive(Default, Clone)]
struct Case {
    name: String,
    since: u32,
    both: String,
    from: String,
    to: String,
    renames: Renames,
    /// Queries that give the same before and after, or what is behind `=>`.
    checks: Vec<(String, Option<String>)>,
    has: Vec<String>,
    lacks: Vec<String>,
    /// The other direction can't work.
    one_way: bool,
}

fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for text in CASES.split("\n--- ").skip(1) {
        let mut case = Case::default();
        let mut part = "";
        for (ix, line) in text.lines().enumerate() {
            if ix == 0 {
                let (name, since) = line.split_once(" since ").unwrap_or((line, "0"));
                (case.name, case.since) = (name.to_owned(), since.parse().unwrap());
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
                "has" => case.has.push(rest.to_owned()),
                "lacks" => case.lacks.push(rest.to_owned()),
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
    let mut object = |kind, detail: Option<&str>| {
        let mut object = ObjectRef::new(kind, name(parts[1]));
        object.detail = detail.map(str::to_owned);
        renames.objects.push((object, name(parts[2])));
    };
    match parts[0] {
        "table" => object(ObjectKind::Relation(RelationKind::Table), None),
        "view" => object(ObjectKind::Relation(RelationKind::View), None),
        "sequence" => object(ObjectKind::Sequence, None),
        "enum" => object(ObjectKind::Type(DataTypeKind::Enum), None),
        "domain" => object(ObjectKind::Type(DataTypeKind::Domain), None),
        "composite" => object(ObjectKind::Type(DataTypeKind::Composite), None),
        "function" => object(ObjectKind::Routine(RoutineKind::Function), Some(parts[3])),
        "schema" => renames
            .objects
            .push((ObjectRef::schema(parts[1]), ObjectName::new(parts[2], ""))),
        "column" => renames
            .columns
            .push((name(parts[1]), parts[2].into(), parts[3].into())),
        "label" => renames
            .labels
            .push((name(parts[1]), parts[2].into(), parts[3].into())),
        other => panic!("{other}"),
    }
}

/// The same renames for the way back.
fn reversed(renames: &Renames) -> Renames {
    let find = |name: &ObjectName| {
        let mut objects = renames.objects.iter();
        let found = objects.find(|(old, _)| old.name == *name);
        if let Some((_, new)) = found {
            return new.clone();
        }
        let schema = renames
            .objects
            .iter()
            .find(|(old, _)| old.kind == ObjectKind::Schema && old.name.schema == name.schema);
        let schema = schema.map_or(&name.schema, |(_, new)| &new.schema);
        ObjectName::new(schema.clone(), name.name.clone())
    };
    let objects = renames.objects.iter().map(|(old, new)| {
        let mut object = old.clone();
        object.name = new.clone();
        (object, old.name.clone())
    });
    let columns = renames.columns.iter();
    let columns = columns.map(|(table, old, new)| (find(table), new.clone(), old.clone()));
    let labels = renames.labels.iter();
    let labels = labels.map(|(name, old, new)| (find(name), new.clone(), old.clone()));
    Renames {
        objects: objects.collect(),
        columns: columns.collect(),
        labels: labels.collect(),
    }
}

/// What is wrong, if anything.
fn try_pair(
    server: &Server,
    from: &str,
    to: &str,
    renames: &Renames,
    case: Option<&Case>,
) -> Result<Plan, String> {
    server.fill(0, from)?;
    server.fill(1, to)?;
    try_filled(server, renames, case)
}

fn try_filled(server: &Server, renames: &Renames, case: Option<&Case>) -> Result<Plan, String> {
    let session = &server.databases[0].1;
    let before = server.read(0);
    let target = server.read(1);
    let checks = case.map_or(&[][..], |case| &case.checks);
    let answer = |sql: &str| -> Result<String, String> {
        let rows = fetch(session, sql).map_err(|error| format!("{error}\n{sql}"))?;
        let count = rows.columns().len();
        let rows = rows.iter().map(|row| {
            let cells = (0..count)
                .map(|ix| row.get(ix))
                .map(|cell| cell.unwrap_or("null").to_owned());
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
    let plan = server.plan(&before, &target, renames);
    let script = plan.to_string();
    let wrong = |what: String| Err(format!("{what}\n\nin\n{script}"));
    let split = server.admin.dialect().split(&script).len();
    if split != plan.steps.len() {
        return wrong(format!(
            "{} steps, but {split} in the text",
            plan.steps.len()
        ));
    }
    if let Err(error) = server.play(0, &plan) {
        return wrong(error);
    }
    let after = server.read(0);
    let different = differences(&unordered(&target), &unordered(&after));
    if !different.is_empty() {
        return wrong(different.join("\n"));
    }
    let again = server.plan(&after, &target, &Renames::default());
    if !again.is_empty() {
        return wrong(format!("Comparing again gives\n{again}"));
    }
    for ((sql, _), expected) in checks.iter().zip(expected) {
        let is = answer(sql)?;
        if is != expected {
            return wrong(format!("{sql} gives {is} instead of {expected}"));
        }
    }
    if let Some(what) = replaced(&before, &after, renames, &plan) {
        return wrong(what);
    }
    Ok(plan)
}

/// A table that stays is the same one to the server, unless the plan says
/// that rows are lost.
fn replaced(before: &Catalog, after: &Catalog, renames: &Renames, plan: &Plan) -> Option<String> {
    let schemas = before.schemas.iter().filter(|schema| !schema.system);
    for schema in schemas {
        let renamed = renames
            .objects
            .iter()
            .find(|(old, _)| old.kind == ObjectKind::Schema && old.name.schema == schema.name);
        let schema_name = renamed.map_or(&schema.name, |(_, new)| &new.schema);
        for table in &schema.relations {
            if !matches!(
                table.kind,
                RelationKind::Table | RelationKind::PartitionedTable
            ) {
                continue;
            }
            let old = ObjectName::new(schema.name.clone(), table.name.clone());
            let new = renames.objects.iter().find(|(object, _)| {
                object.name == old && matches!(object.kind, ObjectKind::Relation(_))
            });
            let new = new.map_or_else(
                || ObjectName::new(schema_name.clone(), table.name.clone()),
                |(_, new)| new.clone(),
            );
            let warned = plan.steps.iter().any(|step| {
                (step.step.object.name == new || step.step.object.name == old)
                    && step
                        .warnings
                        .iter()
                        .any(|warning| matches!(warning, Warning::LosesData(_)))
            });
            match after.relation(&new) {
                Some(after) if after.id != table.id && !warned => {
                    return Some(format!("{new} was replaced without a word"));
                }
                None if !warned => return Some(format!("{new} is gone without a word")),
                _ => {}
            }
        }
    }
    None
}

#[test]
fn one_definition_becomes_another() {
    let only = std::env::var("OTTERBASE_ALTER_CASE").ok();
    let threads: Vec<_> = own_servers()
        .into_iter()
        .map(|url| {
            let only = only.clone();
            std::thread::spawn(move || run_cases(&url, only.as_deref()))
        })
        .collect();
    let mut failures = Vec::new();
    for thread in threads {
        failures.extend(thread.join().unwrap());
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n=== "));
}

fn run_cases(url: &str, only: Option<&str>) -> Vec<String> {
    let server = Server::new(url, "alter");
    let mut failures = Vec::new();
    for case in cases() {
        if case.since > server.major || only.is_some_and(|only| !case.name.contains(only)) {
            continue;
        }
        let (from, to) = (
            format!("{}{}", case.both, case.from),
            format!("{}{}", case.both, case.to),
        );
        let back = reversed(&case.renames);
        let nothing = Renames::default();
        let mut ways = vec![
            ("there", &from, &to, &case.renames, Some(&case)),
            ("back", &to, &from, &back, None),
        ];
        let empty = String::new();
        ways.push(("made", &empty, &to, &nothing, None));
        ways.push(("removed", &to, &empty, &nothing, None));
        for (way, from, to, renames, checks) in ways {
            if way == "back" && case.one_way {
                continue;
            }
            let name = format!("{} ({way}, PostgreSQL {})", case.name, server.major);
            match try_pair(&server, from, to, renames, checks) {
                Ok(plan) => {
                    let script = plan.to_string();
                    if only.is_some() {
                        println!("=== {name}\n{script}");
                    }
                    if checks.is_none() {
                        continue;
                    }
                    for text in case.has.iter().filter(|text| !script.contains(*text)) {
                        failures.push(format!("{name}\nlacks {text}\n{script}"));
                    }
                    for text in case.lacks.iter().filter(|text| script.contains(*text)) {
                        failures.push(format!("{name}\nhas {text}\n{script}"));
                    }
                }
                Err(error) => failures.push(format!("{name}\n{error}")),
            }
        }
    }
    failures
}

/// OTTERBASE_ALTER_SEED runs one pair, OTTERBASE_ALTER_PAIRS says how many.
#[test]
fn random_definitions_become_others() {
    let number = |name: &str| std::env::var(name).ok().and_then(|text| text.parse().ok());
    let seed: Option<u64> = number("OTTERBASE_ALTER_SEED");
    let count = number("OTTERBASE_ALTER_PAIRS").unwrap_or(40);
    let threads: Vec<_> = own_servers()
        .into_iter()
        .enumerate()
        .map(|(ix, url)| {
            std::thread::spawn(move || {
                let server = Server::new(&url, "random");
                let seeds = match seed {
                    Some(seed) => seed..seed + 1,
                    // Each server gets others, which makes for more of them.
                    None => ix as u64 * 1_000_000..ix as u64 * 1_000_000 + count,
                };
                let mut done = 0;
                let mut failures = Vec::new();
                for seed in seeds {
                    match try_random(&server, seed) {
                        Ok(true) => done += 1,
                        Ok(false) => {}
                        Err(error) => failures.push(format!(
                            "seed {seed} on PostgreSQL {}\n{error}",
                            server.major
                        )),
                    }
                }
                eprintln!("PostgreSQL {}: {done} pairs came out right", server.major);
                (done, failures)
            })
        })
        .collect();
    let (mut done, mut failures) = (0, Vec::new());
    for thread in threads {
        let (some, more) = thread.join().unwrap();
        done += some;
        failures.extend(more);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n=== "));
    if seed.is_none() && !own_servers().is_empty() {
        let all = count * own_servers().len() as u64;
        assert!(done > all / 2, "only {done} of {all} got to the end");
    }
}

/// False if the rows didn't allow it, and the plan said so.
fn try_random(server: &Server, seed: u64) -> Result<bool, String> {
    let mut dice = random::Dice(seed);
    let from = random::Model::new(&mut dice);
    let mut to = from.clone();
    for _ in 0..1 + seed % 9 {
        to.change(&mut dice, true);
    }
    let renames = from.renames(&to);
    let (old, new) = (from.sql(true), to.sql(false));
    server.fill(0, &old)?;
    server.fill(1, &new)?;
    let before = server.read(0);
    let target = server.read(1);
    let plan = server.plan(&before, &target, &renames);
    let whole = |error: String| format!("{error}\n\nfrom\n{old}\nto\n{new}\nin\n{plan}");
    let session = &server.databases[0].1;
    let count = |table: &str| {
        let rows = fetch(session, &format!("select count(*) from {table}")).unwrap();
        rows.iter().next().unwrap().text(0).to_owned()
    };
    let kept = from.kept(&to);
    let counts: Vec<_> = kept.iter().map(|(old, _)| count(old)).collect();
    if let Err(error) = server.play(0, &plan) {
        let may_fail = plan.steps.iter().any(|step| {
            error.ends_with(&step.step.sql)
                && step
                    .warnings
                    .iter()
                    .any(|warning| matches!(warning, Warning::MayFail(_)))
        });
        // The class of errors about values, and of rules they break.
        let is_data = ["(22", "(23"].iter().any(|class| error.contains(class));
        return match may_fail && is_data {
            true => Ok(false),
            false => Err(whole(error)),
        };
    }
    let after = server.read(0);
    let different = differences(&unordered(&target), &unordered(&after));
    if !different.is_empty() {
        return Err(whole(different.join("\n")));
    }
    let again = server.plan(&after, &target, &Renames::default());
    if !again.is_empty() {
        return Err(whole(format!("Comparing again gives\n{again}")));
    }
    if let Some(what) = replaced(&before, &after, &renames, &plan) {
        return Err(whole(what));
    }
    for ((_, new), before) in kept.iter().zip(counts) {
        let after = count(new);
        if after != before {
            return Err(whole(format!("{new} has {after} rows instead of {before}")));
        }
    }
    Ok(true)
}
