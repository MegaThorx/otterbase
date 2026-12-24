//! Fills tables with rows that are made up.
//!
//! Each value depends only on the seed, its column, and its row. So the same
//! job always writes the same rows, and a preview shows exactly those.

mod check;
mod pattern;
mod propose;
mod random;
mod value;
mod words;

use std::{collections::HashSet, sync::Arc};

use serde::{Deserialize, Serialize};

pub use self::value::{Generator, Spread};
use self::{
    pattern::Pattern,
    random::{Random, key},
    value::{Ready, Spot},
};
use super::{
    Commit, Control, JobError, Running,
    import::{
        clear, describe,
        load::{Conflict, Loader, Place, Rows},
        open,
    },
};
use crate::{
    Connection, Dialect, Session, TypeCategory,
    catalog::{ConstraintKind, Generated, ObjectName},
    data::TableDetails,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Generate {
    pub table: ObjectName,
    pub rows: u64,
    /// The same number makes the same rows.
    pub seed: u64,
    pub columns: Vec<ColumnPlan>,
    /// Empties the table first.
    #[serde(default)]
    pub truncate: bool,
    #[serde(default)]
    pub commit: Commit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnPlan {
    pub column: String,
    pub generator: Generator,
    /// The share of NULL in percent.
    #[serde(default)]
    pub nulls: u8,
}

/// Rows of a table that others refer to, at most so many.
const MAX_POOL: usize = 100_000;
/// How often another value is tried if one is taken.
const ATTEMPTS: u64 = 200;

impl Generate {
    /// A job with what seems to fit each column.
    pub fn propose(
        connection: &Connection,
        table: &ObjectName,
        rows: u64,
        control: &Control,
    ) -> Result<(Self, TableDetails), JobError> {
        let session = connection.metadata();
        let details = describe(connection, session, table, control)?;
        let today = jiff::ZonedDateTime::now().date();
        let mut job = Self {
            table: table.clone(),
            rows,
            seed: 1,
            columns: propose::propose(&details, today),
            truncate: false,
            commit: Commit::AtEnd,
        };
        job.go_on(connection, control)?;
        Ok((job, details))
    }

    /// Lets numbers that count up go on after the rows that are there.
    pub fn go_on(&mut self, connection: &Connection, control: &Control) -> Result<(), JobError> {
        let session = connection.metadata();
        let dialect = connection.dialect();
        for plan in &mut self.columns {
            let Generator::Sequence { start, step: 1.. } = &mut plan.generator else {
                continue;
            };
            let sql = format!(
                "select max({}) from {}",
                dialect.quote_identifier(&plan.column),
                dialect.qualified_name(&self.table.schema, &self.table.name)
            );
            let found = control.wait(session.fetch(&sql))??;
            let last = found.iter().next().and_then(|row| row.string(0));
            let last = last.and_then(|last| last.parse::<i64>().ok());
            *start = (*start).max(last.unwrap_or(0).saturating_add(1));
        }
        Ok(())
    }

    pub fn problem(&self) -> Option<String> {
        if self.table.name.is_empty() {
            return Some("Choose a table.".into());
        }
        for plan in &self.columns {
            let problem = match &plan.generator {
                Generator::Pattern(regex) => Pattern::new(regex).err(),
                Generator::OneOf(items) if items.is_empty() => {
                    Some("needs at least one value.".into())
                }
                Generator::Number { min, max, .. } if min > max => {
                    Some("the smallest number is larger than the largest.".into())
                }
                Generator::Number { decimals, .. } if *decimals > 15 => {
                    Some("more than 15 decimals aren't possible.".into())
                }
                _ if plan.nulls > 100 => Some("more than 100 % can't be NULL.".into()),
                _ => None,
            };
            if let Some(problem) = problem {
                return Some(format!("{}: {problem}", plan.column));
            }
        }
        None
    }

    /// The statements that change something, for asking whether they may run.
    pub fn statements(&self, dialect: &dyn Dialect) -> Vec<String> {
        let table = dialect.qualified_name(&self.table.schema, &self.table.name);
        let mut statements = Vec::new();
        if self.truncate {
            statements.push(clear(dialect, &table, self.commit));
        }
        let names: Vec<_> = self
            .written()
            .map(|plan| dialect.quote_identifier(&plan.column))
            .collect();
        statements.push(format!(
            "insert into {table} ({}) values (…)",
            names.join(", ")
        ));
        statements
    }

    fn written(&self) -> impl Iterator<Item = &ColumnPlan> {
        let mut plans = self.columns.iter();
        std::iter::from_fn(move || plans.find(|plan| plan.generator != Generator::Default))
    }

    pub fn start(self, connection: Connection) -> Running<u64> {
        Running::start(move |control| self.run(&connection, control))
    }

    /// The first rows, with the names of their columns.
    #[allow(clippy::type_complexity, reason = "a table of values")]
    pub fn preview(
        &self,
        connection: &Connection,
        rows: u64,
        control: &Control,
    ) -> Result<(Vec<String>, Vec<Vec<Option<String>>>), JobError> {
        let mut maker = self.maker(connection, connection.metadata(), control)?;
        let names = self.written().map(|plan| plan.column.clone()).collect();
        let mut found = Vec::new();
        for row in 0..rows.min(self.rows) {
            maker.make(row)?;
            found.push(maker.cells().map(|cell| cell.map(str::to_owned)).collect());
        }
        Ok((names, found))
    }

    /// Returns how many rows were written.
    pub fn run(&self, connection: &Connection, control: &Control) -> Result<u64, JobError> {
        let dialect = connection.dialect();
        let session = open(connection, control)?;
        let run = |sql: &str| -> Result<(), JobError> {
            control.wait(session.fetch(sql))??;
            Ok(())
        };
        if let Some(sql) = dialect.prepare_loading() {
            run(sql)?;
        }
        run(dialect.begin_writing())?;
        // Before anything is removed that others may refer to.
        let mut maker = self.maker(connection, &session, control)?;
        if self.truncate {
            let table = dialect.qualified_name(&self.table.schema, &self.table.name);
            run(&clear(dialect, &table, self.commit))?;
        }
        let in_one = self.commit == Commit::AtEnd;
        if !in_one {
            run("commit")?;
        }
        let details = describe(connection, &session, &self.table, control)?;
        let column = |plan: &ColumnPlan| details.relation.column(&plan.column);
        let is_always = |plan: &ColumnPlan| {
            column(plan).is_some_and(|column| column.generated == Generated::IdentityAlways)
        };
        let place = Place {
            table: self.table.clone(),
            columns: self.written().map(|plan| plan.column.clone()).collect(),
            types: self
                .written()
                .map(|plan| column(plan).map_or(String::new(), |c| c.type_name.clone()))
                .collect(),
            on_conflict: Conflict::Fail,
            overrides_identity: self.written().any(is_always),
            needs_insert: details.relation.row_security,
            is_final: details.is_final,
            is_ambiguous: false,
        };
        let mut rows = Rows::new(place.columns.len());
        let mut loader = Loader::new(&session, control, place, !in_one)?;
        control.progress(|progress| progress.step = self.table.to_string());
        let mut load = |rows: &mut Rows, done: u64| -> Result<(), JobError> {
            loader.load(rows, &mut |refused| {
                Err(JobError::data(format!(
                    "Row {} doesn't fit the table: {}",
                    refused.line, refused.error
                )))
            })?;
            control.progress(|progress| {
                progress.rows = done;
                progress.thousandths = Some((done * 1000 / self.rows.max(1)) as u16);
            });
            Ok(())
        };
        for row in 0..self.rows {
            maker.make(row)?;
            for cell in maker.cells() {
                rows.cell(cell);
            }
            rows.end_row(row + 1);
            if rows.is_full() {
                load(&mut rows, row + 1)?;
            }
        }
        load(&mut rows, self.rows)?;
        if in_one {
            run("commit")?;
        }
        Ok(self.rows)
    }

    fn maker(
        &self,
        connection: &Connection,
        session: &Session,
        control: &Control,
    ) -> Result<Maker, JobError> {
        if let Some(problem) = self.problem() {
            return Err(JobError::invalid(problem));
        }
        let details = describe(connection, session, &self.table, control)?;
        let relation = &details.relation;
        let mut columns: Vec<Made> = Vec::new();
        let mut pools: Vec<(String, Arc<Vec<Vec<String>>>)> = Vec::new();
        for plan in self.written() {
            let Some(column) = relation.column(&plan.column) else {
                let message = format!("{} has no column “{}”.", self.table, plan.column);
                return Err(JobError::invalid(message));
            };
            let mut shared = plan.column.clone();
            let ready = match &plan.generator {
                Generator::Null => Ready::Nothing,
                Generator::Pattern(regex) => {
                    Ready::Pattern(Pattern::new(regex).map_err(JobError::invalid)?)
                }
                Generator::Reference { table, column } => {
                    // Columns of the same key must come from the same row.
                    let mut keys = relation.foreign_keys.iter();
                    let key = keys.find(|key| {
                        key.references == *table
                            && key.columns.contains(&plan.column)
                            && key.referenced_columns.contains(column)
                    });
                    let names = key.map_or_else(
                        || vec![column.clone()],
                        |key| key.referenced_columns.clone(),
                    );
                    shared = key.map_or(shared, |key| key.name.clone());
                    let known = pools.iter().find(|(name, _)| *name == shared);
                    let pool = match known {
                        Some((_, pool)) => pool.clone(),
                        None => {
                            let dialect = connection.dialect();
                            let pool = Arc::new(pool(session, dialect, table, &names, control)?);
                            pools.push((shared.clone(), pool.clone()));
                            pool
                        }
                    };
                    let at = names.iter().position(|name| name == column).unwrap_or(0);
                    match pool.is_empty() {
                        false => Ready::Pool(pool, at),
                        // A table may refer to itself.
                        true if relation.column(&plan.column).is_some_and(|c| c.nullable) => {
                            Ready::Nothing
                        }
                        true => {
                            return Err(JobError::data(format!(
                                "{} has no rows that “{}” could refer to. Fill it first.",
                                table, plan.column
                            )));
                        }
                    }
                }
                other => Ready::Plain(other.clone()),
            };
            columns.push(Made {
                key: key(&plan.column),
                shared: key(&shared),
                nulls: if column.nullable { plan.nulls } else { 0 },
                ready,
                unique: false,
                max: length(&column.type_name),
                attempt: 0,
                text: String::new(),
                is_null: false,
                writes: match (&plan.generator, column.category) {
                    (Generator::Boolean { .. }, TypeCategory::Number) => Writes::Digits,
                    (Generator::DateTime { .. }, _)
                        if is_moment(&column.type_name)
                            && !connection.dialect().has_dynamic_types() =>
                    {
                        Writes::Moments
                    }
                    _ => Writes::Plain,
                },
                name: plan.column.clone(),
            });
        }
        let mut keys: Vec<Vec<String>> = relation
            .constraints
            .iter()
            .filter(|c| matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique))
            .map(|constraint| constraint.columns.clone())
            .collect();
        keys.extend(
            relation
                .indexes
                .iter()
                .filter(|index| index.unique)
                .filter_map(|index| index.columns.iter().cloned().collect::<Option<Vec<_>>>()),
        );
        keys.sort();
        keys.dedup();
        let ignores_case = connection.dialect().ignores_case();
        let mut watched = Vec::new();
        for names in keys {
            let places: Option<Vec<usize>> = names
                .iter()
                .map(|name| columns.iter().position(|column| column.name == *name))
                .collect();
            // Otherwise the server fills in a part of it.
            let Some(places) = places.filter(|places| !places.is_empty()) else {
                continue;
            };
            if let [place] = places[..] {
                let made = &mut columns[place];
                let is_plain = !matches!(made.ready, Ready::Pool(..))
                    || made.shared == made.key
                    || relation
                        .foreign_keys
                        .iter()
                        .any(|key| key.columns == [made.name.clone()]);
                let distinct = made.ready.distinct().filter(|_| is_plain);
                if let Some(distinct) = distinct {
                    let needed = self.rows - self.rows * u64::from(made.nulls) / 200;
                    if distinct < needed {
                        return Err(JobError::data(format!(
                            "“{}” must be unique, but there are only {distinct} different values \
                             for {} rows.",
                            made.name, self.rows
                        )));
                    }
                    made.unique = true;
                    // Text that gets cut may no longer be different.
                    let is_mixed = ignores_case && matches!(made.ready, Ready::Pattern(_));
                    if distinct >= self.rows && made.max.is_none() && !is_mixed {
                        continue;
                    }
                }
            }
            watched.push((places, HashSet::new()));
        }
        Ok(Maker {
            seed: self.seed,
            columns,
            keys: watched,
            ignores_case,
        })
    }
}

/// The most characters a type like `varchar(20)` takes.
fn length(type_name: &str) -> Option<usize> {
    let (base, rest) = type_name.split_once('(')?;
    let is_text = base.contains("char");
    let size = rest.split(')').next()?.parse().ok()?;
    is_text.then_some(size)
}

/// Rows that others may refer to.
fn pool(
    session: &Session,
    dialect: &dyn Dialect,
    table: &ObjectName,
    columns: &[String],
    control: &Control,
) -> Result<Vec<Vec<String>>, JobError> {
    let quoted: Vec<_> = columns
        .iter()
        .map(|name| dialect.quote_identifier(name))
        .collect();
    let names = quoted.join(", ");
    let filled: Vec<_> = quoted
        .iter()
        .map(|name| format!("{name} is not null"))
        .collect();
    let sql = format!(
        "select {names} from {} where {} order by {names}",
        dialect.qualified_name(&table.schema, &table.name),
        filled.join(" and ")
    );
    let rows = control.wait(session.fetch(&dialect.page(&sql, MAX_POOL as u64, 0)))??;
    let row = |row: crate::Row| {
        let cells = (0..columns.len()).map(|ix| row.string(ix).unwrap_or_default());
        cells.collect()
    };
    Ok(rows.iter().map(row).collect())
}

/// One column while rows are made.
struct Made {
    name: String,
    key: u64,
    shared: u64,
    nulls: u8,
    ready: Ready,
    unique: bool,
    max: Option<usize>,
    attempt: u64,
    text: String,
    is_null: bool,
    writes: Writes,
}

enum Writes {
    Plain,
    /// 1 and 0 for true and false.
    Digits,
    /// Some hours don't exist where the clock is set forward, so it is UTC.
    Moments,
}

/// MySQL's `timestamp`, which the time zone of the session has a say in.
fn is_moment(type_name: &str) -> bool {
    let rest = type_name.strip_prefix("timestamp");
    rest.is_some_and(|rest| !rest.contains(" time zone"))
}

struct Maker {
    seed: u64,
    columns: Vec<Made>,
    /// The columns of each key that must not repeat, and what was there.
    keys: Vec<(Vec<usize>, HashSet<u64>)>,
    /// `A` and `a` are the same in a key.
    ignores_case: bool,
}

impl Made {
    fn write(&mut self, seed: u64, row: u64) {
        self.text.clear();
        let random = |key| Random::new(seed, key, row, self.attempt);
        let is_null = Random::new(seed, !self.key, row, 0).below(100) < u64::from(self.nulls);
        let mut spot = Spot {
            row,
            seed: seed ^ self.shared,
            random: random(self.key),
            person: random(key("person")),
            place: random(key("place")),
            shared: random(self.shared),
            // Another try has to give something else.
            unique: self.unique && self.attempt == 0,
            text: &mut self.text,
        };
        self.is_null = is_null || !self.ready.write(&mut spot);
        match self.writes {
            Writes::Plain => {}
            Writes::Digits => {
                let is_true = self.text == "true";
                self.text.replace_range(.., if is_true { "1" } else { "0" });
            }
            Writes::Moments => self.text.push_str("+00:00"),
        }
        if let Some(max) = self.max
            && let Some((end, _)) = self.text.char_indices().nth(max)
        {
            self.text.truncate(end);
        }
    }
}

impl Maker {
    fn cells(&self) -> impl Iterator<Item = Option<&str>> {
        let cell = |made: &Made| (!made.is_null).then_some(());
        self.columns
            .iter()
            .map(move |made| cell(made).map(|()| made.text.as_str()))
    }

    /// The values of a key, or `None` if one is NULL, which is never taken.
    fn hash(&self, places: &[usize]) -> Option<u64> {
        let mut hash = 0;
        for place in places {
            let made = &self.columns[*place];
            if made.is_null {
                return None;
            }
            let text = match self.ignores_case {
                true => key(&made.text.to_lowercase()),
                false => key(&made.text),
            };
            hash = Random::new(hash, text, 0, 0).next();
        }
        Some(hash)
    }

    fn make(&mut self, row: u64) -> Result<(), JobError> {
        for made in &mut self.columns {
            made.attempt = 0;
            made.write(self.seed, row);
        }
        for attempt in 1.. {
            let taken = self.keys.iter().position(|(places, seen)| {
                self.hash(places).is_some_and(|hash| seen.contains(&hash))
            });
            let Some(taken) = taken else { break };
            let places = self.keys[taken].0.clone();
            if attempt > ATTEMPTS {
                let names: Vec<_> = places.iter().map(|ix| &*self.columns[*ix].name).collect();
                return Err(JobError::data(format!(
                    "No new values were found for “{}”, which must be unique, after {row} rows. \
                     Choose values with more variety.",
                    names.join(", ")
                )));
            }
            for place in places {
                self.columns[place].attempt = attempt;
                self.columns[place].write(self.seed, row);
            }
        }
        let hashes: Vec<_> = self
            .keys
            .iter()
            .map(|(places, _)| self.hash(places))
            .collect();
        for ((_, seen), hash) in self.keys.iter_mut().zip(hashes) {
            seen.extend(hash);
        }
        Ok(())
    }
}
