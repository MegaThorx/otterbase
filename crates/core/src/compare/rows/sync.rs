//! Makes the chosen differences between tables.
//!
//! The rows go into temporary tables first. There they are read again and
//! compared with what they should be, before any table changes. The rows that
//! will change are locked and must still be what they were when they were
//! compared. Only then a few statements change the tables, all in one
//! transaction.

use std::{
    collections::{BTreeSet, HashMap, hash_map::Entry},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use super::{
    Paired, PairedColumn, TableDiff, describe, open,
    pair::rows,
    prepare,
    read::{Side, Stream, describe as describe_key},
    spool::{RowDiff, RowState, Writer},
};
use crate::{
    Cell, Connection, Dialect, Session, Stored,
    catalog::{
        ForeignKey, ForeignKeyAction, Generated, Introspect, ObjectKind, ObjectName, ObjectRef,
        RelationKind,
    },
    compare::{
        dialect::RowDialect,
        value::{Value, fit},
    },
    data::TableDetails,
    transfer::{
        Control, JobError, closed,
        load::{Conflict, Loader, Place, Refused, Rows},
    },
};

/// Which of the differences to make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RowChoice {
    pub insert: bool,
    pub update: bool,
    /// Off unless somebody says so.
    pub delete: bool,
    /// Rows to leave as they are, by their number among all differences.
    #[serde(skip)]
    pub except: BTreeSet<u64>,
}

impl Default for RowChoice {
    fn default() -> Self {
        Self {
            insert: true,
            update: true,
            delete: false,
            except: BTreeSet::new(),
        }
    }
}

impl RowChoice {
    pub fn has(&self, state: RowState) -> bool {
        match state {
            RowState::Missing => self.insert,
            RowState::Different => self.update,
            RowState::Extra => self.delete,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncOptions {
    /// Rows of other tables may be removed or changed because they refer to
    /// one that is deleted.
    pub may_cascade: bool,
    /// Keeps triggers from running, where the database can do that.
    pub without_triggers: bool,
}

impl SyncOptions {
    /// What was asked for is never left out without a word.
    fn check(&self, rows: &dyn RowDialect) -> Result<(), JobError> {
        match self.without_triggers && !rows.pauses_triggers() {
            true => Err(JobError::invalid(
                "This database can't keep triggers from running.",
            )),
            false => Ok(()),
        }
    }
}

/// A table with the differences to make.
#[derive(Debug, Clone)]
pub struct TableSync {
    pub diff: TableDiff,
    pub choice: RowChoice,
}

impl TableSync {
    /// How many rows of a state are chosen.
    pub fn count(&self, state: RowState) -> u64 {
        if !self.choice.has(state) {
            return 0;
        }
        let all = self.diff.rows.count(Some(state));
        let left_out = self.choice.except.iter().filter(|id| {
            let row = self.diff.rows.read(None, **id, 1);
            row.is_ok_and(|rows| rows.first().is_some_and(|(_, row)| row.state == state))
        });
        all - left_out.count() as u64
    }

    pub(super) fn each(
        &self,
        state: RowState,
        mut visit: impl FnMut(RowDiff) -> Result<(), JobError>,
    ) -> Result<(), JobError> {
        if !self.choice.has(state) {
            return Ok(());
        }
        self.diff
            .rows
            .each(state, |id, row| match self.choice.except.contains(&id) {
                true => Ok(()),
                false => visit(row),
            })
    }

    /// Which columns the chosen updates change.
    pub(super) fn changed(&self) -> Result<Vec<usize>, JobError> {
        let mut changed = vec![false; self.diff.pair.columns.len()];
        self.each(RowState::Different, |row| {
            for (all, one) in changed.iter_mut().zip(row.changed) {
                *all |= one;
            }
            Ok(())
        })?;
        let changed = changed.into_iter().enumerate();
        Ok(changed
            .filter_map(|(ix, changed)| changed.then_some(ix))
            .collect())
    }
}

/// Everything to change in one database.
#[derive(Debug, Clone)]
pub struct Sync {
    pub tables: Vec<TableSync>,
    pub options: SyncOptions,
}

/// What was done.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Synced {
    pub inserted: u64,
    pub updated: u64,
    pub deleted: u64,
    pub notes: Vec<String>,
}

/// Rows of one table that change in the same way.
struct Step<'a> {
    table: &'a TableSync,
    details: &'a TableDetails,
    state: RowState,
    count: u64,
    /// Columns of the pair that are in the temporary table.
    columns: Vec<usize>,
    stage: ObjectName,
}

/// The value of a row to be written, as text for the table it goes to.
fn value<'a>(
    column: &PairedColumn,
    row: &'a RowDiff,
    ix: usize,
) -> Result<Option<Value<'a>>, String> {
    let is_new = match row.state {
        RowState::Missing => true,
        RowState::Different => row.changed[ix] && !column.is_key,
        RowState::Extra => false,
    };
    let (cell, shape) = match is_new {
        true => (&row.wanted[ix], &column.wanted_shape),
        false => (&row.now[ix], &column.now_shape),
    };
    match cell {
        None => Ok(None),
        Some(text) => fit(text, shape, &column.now_shape).map(Some),
    }
}

fn cell(value: &Option<Stored>) -> Cell<'_> {
    value.as_ref().map_or_else(Cell::default, Cell::from)
}

/// `t.a`, with quotes.
fn of(alias: &str, name: &str, dialect: &dyn Dialect) -> String {
    format!("{alias}.{}", dialect.quote_identifier(name))
}

impl Step<'_> {
    fn pair(&self) -> &Paired {
        &self.table.diff.pair
    }

    fn table(&self, dialect: &dyn Dialect) -> String {
        dialect.qualified_name(&self.pair().now.schema, &self.pair().now.name)
    }

    fn stage(&self, dialect: &dyn Dialect) -> String {
        dialect.qualified_name(&self.stage.schema, &self.stage.name)
    }

    fn create(&self, dialect: &dyn Dialect) -> String {
        let columns = self.columns.iter().map(|ix| {
            let name = &self.pair().columns[*ix].now;
            format!(", t.{} as c{ix}", dialect.quote_identifier(name))
        });
        format!(
            "create temporary table {} as select 0 as n{} from {} as t where 0 = 1",
            self.stage(dialect),
            columns.collect::<String>(),
            self.table(dialect)
        )
    }

    /// Finds the rows of the table called `alias` for those of the temporary table `s`.
    fn on(&self, alias: &str, dialect: &dyn Dialect, rows: &dyn RowDialect) -> String {
        let key = self.pair().key().iter().enumerate().map(|(ix, column)| {
            let name = of(alias, &column.now, dialect);
            rows.same(
                &name,
                &format!("s.c{ix}"),
                &column.now_shape,
                column.nullable,
            )
        });
        key.collect::<Vec<_>>().join(" and ")
    }

    /// What changes the table.
    fn change(&self, dialect: &dyn Dialect, rows: &dyn RowDialect) -> String {
        let (table, stage) = (self.table(dialect), self.stage(dialect));
        let on = self.on("t", dialect, rows);
        let columns = &self.pair().columns;
        match self.state {
            RowState::Missing => {
                let names = self
                    .columns
                    .iter()
                    .map(|ix| dialect.quote_identifier(&columns[*ix].now));
                let values: Vec<_> = self.columns.iter().map(|ix| format!("s.c{ix}")).collect();
                let has_identity = self.columns.iter().any(|ix| columns[*ix].is_identity);
                format!(
                    "{} {table} ({}){} select {} from {stage} as s order by s.n",
                    dialect.insert_into(),
                    names.collect::<Vec<_>>().join(", "),
                    if has_identity { rows.overriding() } else { "" },
                    values.join(", ")
                )
            }
            RowState::Different => {
                let set = self.columns.iter().filter(|ix| !columns[**ix].is_key);
                let set: Vec<_> = set
                    .map(|ix| {
                        (
                            dialect.quote_identifier(&columns[*ix].now),
                            format!("c{ix}"),
                        )
                    })
                    .collect();
                rows.update(&table, &stage, &on, &set)
            }
            RowState::Extra => rows.delete(&table, &stage, &on),
        }
    }

    /// Reads the rows of the table that this is about, or what is ready for
    /// them, each after its number.
    fn read(
        &self,
        columns: &[usize],
        is_stage: bool,
        dialect: &dyn Dialect,
        rows: &dyn RowDialect,
    ) -> String {
        let read = columns.iter().map(|ix| {
            let column = &self.pair().columns[*ix];
            let name = match is_stage {
                true => format!("s.c{ix}"),
                false => of("t", &column.now, dialect),
            };
            format!(", {}", rows.read(&name, &column.now_shape))
        });
        let read: String = read.collect();
        let stage = self.stage(dialect);
        match is_stage {
            true => format!("select s.n{read} from {stage} as s order by s.n"),
            false => format!(
                "select s.n{read} from {stage} as s join {} as t on {} order by s.n",
                self.table(dialect),
                self.on("t", dialect, rows)
            ),
        }
    }

    fn name(&self) -> &ObjectName {
        &self.pair().now
    }

    /// How a row is called in a message.
    fn row(&self, row: &RowDiff) -> String {
        let cells = if row.now.is_empty() {
            &row.wanted
        } else {
            &row.now
        };
        describe_key(self.pair(), Side::Now, &cells[..self.pair().keys])
    }
}

/// The work while it runs.
struct Work<'a> {
    session: &'a Session,
    control: &'a Control,
    dialect: &'static dyn Dialect,
    rows: &'static dyn RowDialect,
}

impl Work<'_> {
    fn run(&self, sql: &str) -> Result<u64, JobError> {
        Ok(self.control.wait(self.session.fetch(sql))??.affected())
    }

    fn count(&self, sql: &str) -> Result<u64, JobError> {
        let rows = self.control.wait(self.session.fetch(sql))??;
        let count = rows.iter().next().and_then(|row| row.get(0)?.parse().ok());
        count.ok_or_else(|| JobError::data("The database didn't count the rows."))
    }

    /// Fills the temporary table, and makes sure that it holds what it should.
    fn fill(&self, step: &Step) -> Result<(), JobError> {
        const SHOWN: usize = 10;
        self.control.progress(|progress| {
            progress.step = format!("Preparing {}", step.name());
            progress.rows = 0;
            progress.thousandths = None;
        });
        let columns = &step.pair().columns;
        let mut types = vec!["int".to_owned()];
        types.extend(step.columns.iter().map(|ix| columns[*ix].now_type.clone()));
        let mut names = vec!["n".to_owned()];
        names.extend(step.columns.iter().map(|ix| format!("c{ix}")));
        let place = Place {
            table: step.stage.clone(),
            columns: names,
            types,
            on_conflict: Conflict::Fail,
            overrides_identity: false,
            needs_insert: false,
            is_final: false,
            is_ambiguous: false,
        };
        let mut loader = Loader::new(self.session, self.control, place, false)?;
        let mut batch = Rows::new(step.columns.len() + 1);
        let mut names: Vec<String> = Vec::new();
        let (mut number, mut bad, mut examples) = (0_u64, 0_u64, Vec::new());
        let mut send = |batch: &mut Rows,
                        names: &mut Vec<String>,
                        bad: &mut u64,
                        examples: &mut Vec<String>| {
            loader.load(batch, &mut |refused: Refused| {
                *bad += 1;
                if examples.len() < SHOWN {
                    examples.push(format!("{}: {}", names[refused.row], refused.error));
                }
                Ok(())
            })?;
            names.clear();
            Ok::<_, JobError>(())
        };
        step.table.each(step.state, |row| {
            number += 1;
            batch.cell(Some(&number.to_string()));
            let mut problem = None;
            for ix in &step.columns {
                match value(&columns[*ix], &row, *ix) {
                    Ok(None) => batch.cell(None),
                    Ok(Some(value)) => batch.stored_cell(value.cell()),
                    Err(why) => {
                        problem = Some(format!("{} {why}", columns[*ix].now));
                        break;
                    }
                }
            }
            match problem {
                Some(problem) => {
                    batch.discard_row();
                    bad += 1;
                    if examples.len() < SHOWN {
                        examples.push(format!("{}: {problem}", step.row(&row)));
                    }
                }
                None => {
                    batch.end_row(number);
                    names.push(step.row(&row));
                }
            }
            if batch.is_full() {
                send(&mut batch, &mut names, &mut bad, &mut examples)?;
                self.control.progress(|progress| progress.rows = number);
            }
            Ok(())
        })?;
        send(&mut batch, &mut names, &mut bad, &mut examples)?;
        let key: Vec<_> = (0..step.pair().keys).map(|ix| format!("c{ix}")).collect();
        if let Some(sql) = self.rows.stage_key(&step.stage, &key.join(", ")) {
            self.run(&sql)?;
        }
        if bad > 0 {
            let rows = if bad == 1 { "row" } else { "rows" };
            let more = match bad as usize > examples.len() {
                true => "\n…",
                false => "",
            };
            return Err(JobError::data(format!(
                "{bad} {rows} of {} can't be written, so nothing was changed.\n{}{more}",
                step.name(),
                examples.join("\n")
            )));
        }
        let sql = step.read(&step.columns, true, self.dialect, self.rows);
        self.check(step, sql, &step.columns, |row| {
            Err(JobError::data(format!(
                "The database changed values of {} for {} on the way, so nothing was changed.",
                step.name(),
                step.row(row)
            )))
        })
    }

    /// Goes through what the server has for the rows of a step. `differs` is
    /// asked about each that isn't what it should be, or isn't there.
    fn check(
        &self,
        step: &Step,
        sql: String,
        columns: &[usize],
        mut differs: impl FnMut(&RowDiff) -> Result<(), JobError>,
    ) -> Result<(), JobError> {
        let mut stream = Stream::start(self.session, sql);
        let mut is_up = stream.next(self.control)?;
        let mut number = 0_u64;
        step.table.each(step.state, |row| {
            number += 1;
            let found = stream
                .cell(0)
                .filter(|_| is_up)
                .and_then(|n| n.parse::<u64>().ok());
            if found != Some(number) {
                return differs(&row);
            }
            let is_same = columns.iter().enumerate().all(|(place, ix)| {
                let column = &step.pair().columns[*ix];
                let meaning = column.now_shape.meaning(&column.now_shape);
                match (value(column, &row, *ix), Value::of(stream.value(place + 1))) {
                    (Ok(None), None) => true,
                    (Ok(Some(wanted)), Some(found)) => {
                        wanted == found || meaning.is_some_and(|m| m.same(wanted, found))
                    }
                    _ => false,
                }
            });
            if !is_same {
                differs(&row)?;
            }
            is_up = stream.next(self.control)?;
            Ok(())
        })?;
        match is_up {
            // Another row with the same key.
            true => Err(JobError::data(format!(
                "Rows of {} can't be told apart, so nothing was changed.",
                step.name()
            ))),
            false => Ok(()),
        }
    }

    /// Locks the rows to change. They must be as they were.
    fn lock(&self, step: &Step) -> Result<(), JobError> {
        self.control.progress(|progress| {
            progress.step = format!("Checking {}", step.name());
        });
        let changed = |row: &RowDiff| {
            JobError::data(format!(
                "Somebody changed {} since it was compared: {}. Nothing was changed. Compare \
                 again.",
                step.name(),
                step.row(row)
            ))
        };
        let all: Vec<_> = (0..step.pair().columns.len()).collect();
        let sql = step.read(&all, false, self.dialect, self.rows);
        let mut stream = Stream::start(self.session, sql + self.rows.lock());
        let mut is_up = stream.next(self.control)?;
        let mut number = 0_u64;
        step.table.each(step.state, |row| {
            number += 1;
            let found = stream
                .cell(0)
                .filter(|_| is_up)
                .and_then(|n| n.parse::<u64>().ok());
            if step.state == RowState::Missing {
                return match found == Some(number) {
                    true => Err(changed(&row)),
                    false => Ok(()),
                };
            }
            let is_same = found == Some(number)
                && all
                    .iter()
                    .all(|ix| stream.value(ix + 1) == cell(&row.now[*ix]));
            if !is_same {
                return Err(changed(&row));
            }
            is_up = stream.next(self.control)?;
            Ok(())
        })
    }

    /// Rows of other tables that would go along with those to delete.
    fn check_cascades(&self, step: &Step) -> Result<(), JobError> {
        let (dialect, rows) = (self.dialect, self.rows);
        let name = |table: &ObjectName| dialect.qualified_name(&table.schema, &table.name);
        for reference in &step.details.referenced_by {
            let what = match reference.key.on_delete {
                ForeignKeyAction::NoAction | ForeignKeyAction::Restrict => continue,
                ForeignKeyAction::Cascade => "be deleted",
                ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault => "be changed",
            };
            let pairs = reference
                .key
                .columns
                .iter()
                .zip(&reference.key.referenced_columns);
            let refers: Vec<_> = pairs
                .map(|(from, to)| format!("{} = {}", of("c", from, dialect), of("t", to, dialect)))
                .collect();
            let mut sql = format!(
                "select count(*) from {} as c join {} as t on {} join {} as s on {}",
                name(&reference.table),
                step.table(dialect),
                refers.join(" and "),
                step.stage(dialect),
                step.on("t", dialect, rows)
            );
            if reference.table == *step.name() {
                let on = step.on("c", dialect, rows);
                sql += &format!(
                    " where not exists (select 1 from {} as s where {on})",
                    step.stage(dialect)
                );
            }
            let count = self.count(&sql)?;
            if count > 0 {
                let rows = if count == 1 { "row" } else { "rows" };
                return Err(JobError::data(format!(
                    "{count} {rows} of {} would {what} together with those of {} they refer to. \
                     Nothing was changed.",
                    reference.table,
                    step.name()
                )));
            }
        }
        Ok(())
    }

    /// How many rows refer to one that isn't there.
    fn orphans(&self, table: &ObjectName, key: &ForeignKey) -> Result<u64, JobError> {
        self.count(&orphans(table, key, self.dialect))
    }
}

/// Counts the rows that refer to others which aren't there.
pub(in crate::compare) fn orphans(
    table: &ObjectName,
    key: &ForeignKey,
    dialect: &dyn Dialect,
) -> String {
    let name = |table: &ObjectName| dialect.qualified_name(&table.schema, &table.name);
    let pairs = key.columns.iter().zip(&key.referenced_columns);
    let on =
        pairs.map(|(from, to)| format!("{} = {}", of("c", from, dialect), of("p", to, dialect)));
    let filled = key
        .columns
        .iter()
        .map(|from| format!("{} is not null", of("c", from, dialect)));
    format!(
        "select count(*) from {} as c left join {} as p on {} where {} and {} is null",
        name(table),
        name(&key.references),
        on.collect::<Vec<_>>().join(" and "),
        filled.collect::<Vec<_>>().join(" and "),
        of("p", &key.referenced_columns[0], dialect)
    )
}

impl Sync {
    /// The tables that others refer to come first.
    pub(super) fn sorted<'a>(
        &'a self,
        details: &'a [TableDetails],
    ) -> Vec<(&'a TableSync, &'a TableDetails)> {
        let mut left: Vec<_> = self.tables.iter().zip(details).collect();
        let mut sorted = Vec::new();
        while !left.is_empty() {
            let is_free = |(table, details): &(&TableSync, &TableDetails)| {
                let mut keys = details.relation.foreign_keys.iter();
                let name = &table.diff.pair.now;
                !keys.any(|key| {
                    key.references != *name
                        && left
                            .iter()
                            .any(|(other, _)| other.diff.pair.now == key.references)
                })
            };
            // In a circle, any of them.
            let next = left.iter().position(is_free).unwrap_or(0);
            sorted.push(left.remove(next));
        }
        sorted
    }

    fn steps<'a>(
        &'a self,
        details: &'a [TableDetails],
        rows: &dyn RowDialect,
    ) -> Result<Vec<Step<'a>>, JobError> {
        self.options.check(rows)?;
        let sorted = self.sorted(details);
        let mut steps = Vec::new();
        // Deleting goes first, as a new row can have a value that must be
        // unique, and starts with the tables that refer to others.
        let deletes = sorted.iter().rev().map(|table| (table, RowState::Extra));
        let inserts = sorted.iter().map(|table| (table, RowState::Missing));
        let updates = sorted.iter().map(|table| (table, RowState::Different));
        for ((table, details), state) in deletes.chain(inserts).chain(updates) {
            let count = table.count(state);
            if count == 0 {
                continue;
            }
            let pair = &table.diff.pair;
            let columns = match state {
                RowState::Missing => (0..pair.columns.len()).collect(),
                RowState::Different => {
                    let changed = table.changed()?;
                    let changed = changed.into_iter().filter(|ix| *ix >= pair.keys);
                    (0..pair.keys).chain(changed).collect()
                }
                RowState::Extra => (0..pair.keys).collect(),
            };
            steps.push(Step {
                table,
                details,
                state,
                count,
                columns,
                stage: rows.stage(&pair.now, steps.len()),
            });
        }
        Ok(steps)
    }

    /// What will change tables, for asking whether it may. The rows come from
    /// temporary tables, which are filled before.
    pub fn statements(&self, dialect: &dyn Dialect) -> Result<Vec<String>, JobError> {
        let rows = rows(dialect)?;
        let details = vec![TableDetails::default(); self.tables.len()];
        let mut statements = Vec::new();
        for step in self.steps(&details, rows)? {
            if self.options.without_triggers
                && let Some((stop, start)) = rows.pause_triggers(&step.table(dialect))
                && !statements.contains(&stop)
            {
                statements.extend([stop, start]);
            }
            statements.push(step.change(dialect, rows));
        }
        Ok(statements)
    }

    /// The same for tables that nobody has compared yet, whatever the rows are.
    pub fn templates(
        pairs: Vec<Paired>,
        choice: &RowChoice,
        options: &SyncOptions,
        dialect: &dyn Dialect,
    ) -> Result<Vec<String>, JobError> {
        let rows = rows(dialect)?;
        options.check(rows)?;
        let details = TableDetails::default();
        let mut statements = Vec::new();
        for pair in pairs {
            let table = TableSync {
                diff: TableDiff {
                    alike: Vec::new(),
                    pair: Arc::new(pair),
                    rows: Arc::new(Writer::new()?.finish()?),
                    now: 0,
                    wanted: 0,
                    same: 0,
                },
                choice: choice.clone(),
            };
            let all = table.diff.pair.columns.len();
            for state in [RowState::Extra, RowState::Missing, RowState::Different] {
                let step = Step {
                    table: &table,
                    details: &details,
                    state,
                    count: 0,
                    columns: (0..all).collect(),
                    stage: rows.stage(&table.diff.pair.now, statements.len()),
                };
                let is_empty = state == RowState::Different && all == table.diff.pair.keys;
                if !choice.has(state) || is_empty {
                    continue;
                }
                if options.without_triggers
                    && let Some((stop, start)) = rows.pause_triggers(&step.table(dialect))
                    && !statements.contains(&stop)
                {
                    statements.extend([stop, start]);
                }
                statements.push(step.change(dialect, rows));
            }
        }
        Ok(statements)
    }

    /// The tables with chosen rows that keep what was done, whatever comes after.
    pub fn final_tables(
        &self,
        connection: &Connection,
        control: &Control,
    ) -> Result<Vec<String>, JobError> {
        let mut found = Vec::new();
        for table in &self.tables {
            let counts = RowState::ALL.map(|state| table.count(state));
            let name = &table.diff.pair.now;
            if counts.iter().sum::<u64>() > 0 && describe(connection, name, control)?.is_final {
                found.push(name.to_string());
            }
        }
        Ok(found)
    }

    /// Which triggers will run for the chosen rows.
    pub fn triggers(
        &self,
        connection: &Connection,
        control: &Control,
    ) -> Result<Vec<String>, JobError> {
        let mut found = Vec::new();
        for table in &self.tables {
            let counts = RowState::ALL.map(|state| table.count(state));
            if counts.iter().sum::<u64>() == 0 {
                continue;
            }
            let object = ObjectRef::new(
                ObjectKind::Relation(RelationKind::Table),
                table.diff.pair.now.clone(),
            );
            let read = control.wait(connection.introspect(Introspect::object(&object)).recv())?;
            let catalog = read.map_err(|_| closed())??;
            let Some(relation) = catalog.relation(&object.name) else {
                continue;
            };
            for trigger in relation.triggers.iter().filter(|trigger| trigger.enabled) {
                found.push(format!("{} of {}", trigger.name, object.name));
            }
        }
        Ok(found)
    }

    pub fn run(&self, connection: &Connection, control: &Control) -> Result<Synced, JobError> {
        let dialect = connection.dialect();
        let rows = rows(dialect)?;
        let mut details = Vec::new();
        for table in &self.tables {
            details.push(describe(connection, &table.diff.pair.now, control)?);
        }
        let mut done = Synced::default();
        let triggers = self.triggers(connection, control)?;
        let steps = self.steps(&details, rows)?;
        if steps.is_empty() {
            return Ok(done);
        }
        let session = open(connection, control)?;
        prepare(&session, 0, control)?;
        let work = Work {
            session: &session,
            control,
            dialect,
            rows,
        };
        if let Some(strict) = rows.strict() {
            work.run(strict)?;
        }
        // Before the transaction, as not every server allows it within.
        for step in &steps {
            work.run(&step.create(dialect))?;
        }
        work.run(dialect.begin_writing())?;
        let is_final = details.iter().any(|details| details.is_final);
        if is_final {
            done.notes.push(
                "Some of these tables can't take anything back. Whatever was done before an \
                 error stays."
                    .into(),
            );
        }
        // Leaving the session takes back everything that isn't committed, and
        // the temporary tables with it.
        self.change(&work, &steps, &details, &triggers, &mut done)?;
        work.run("commit")?;
        Ok(done)
    }

    fn change(
        &self,
        work: &Work,
        steps: &[Step],
        details: &[TableDetails],
        triggers: &[String],
        done: &mut Synced,
    ) -> Result<(), JobError> {
        let (dialect, rows) = (work.dialect, work.rows);
        for step in steps {
            work.fill(step)?;
        }
        for step in steps {
            work.lock(step)?;
        }
        let mut paused = Vec::new();
        if self.options.without_triggers {
            for step in steps {
                if let Some(pause) = rows.pause_triggers(&step.table(dialect))
                    && !paused.contains(&pause)
                {
                    work.run(&pause.0)?;
                    paused.push(pause);
                }
            }
        }
        let has_triggers = !triggers.is_empty() && paused.is_empty();
        // Where the keys aren't checked by the server, they are counted here.
        let pause = rows.pause_keys();
        let mut keys: HashMap<(ObjectName, String), (ForeignKey, u64)> = HashMap::new();
        if pause.is_some() {
            for details in details {
                let own = details.relation.foreign_keys.iter();
                let own = own.map(|key| (&details.name, key));
                let others = details.referenced_by.iter().map(|r| (&r.table, &r.key));
                for (table, key) in own.chain(others) {
                    let id = (table.clone(), key.name.clone());
                    if let Entry::Vacant(place) = keys.entry(id) {
                        let mut key = key.clone();
                        if key.references == ObjectName::default() {
                            key.references = details.name.clone();
                        }
                        let count = work.orphans(table, &key)?;
                        place.insert((key, count));
                    }
                }
            }
        }
        let mut left: Vec<&Step> = steps.iter().collect();
        let mut problem: Option<JobError> = None;
        while !left.is_empty() {
            let mut waiting = Vec::new();
            let before = left.len();
            for step in left {
                work.control.progress(|progress| {
                    progress.step = format!("Changing {}", step.name());
                });
                let is_delete = step.state == RowState::Extra;
                if is_delete && !self.options.may_cascade && pause.is_none() {
                    work.check_cascades(step)?;
                }
                // Deleting may set off what the user allowed.
                let pause = pause.filter(|_| !(is_delete && self.options.may_cascade));
                if let Some((stop, _)) = pause {
                    work.run(stop)?;
                }
                work.run("savepoint otterbase_step")?;
                let result = work
                    .control
                    .wait(work.session.fetch(&step.change(dialect, rows)))?;
                let changed = match result {
                    Ok(rows) => rows.affected(),
                    // It can work once another table is done.
                    Err(error) if dialect.is_row_error(&error) => {
                        work.run("rollback to savepoint otterbase_step")?;
                        if let Some((_, start)) = pause {
                            work.run(start)?;
                        }
                        let error = JobError::from(error).during(step.name());
                        problem.get_or_insert(error);
                        waiting.push(step);
                        continue;
                    }
                    Err(error) => return Err(JobError::from(error).during(step.name())),
                };
                work.run("release savepoint otterbase_step")?;
                if let Some((_, start)) = pause {
                    work.run(start)?;
                }
                match step.state {
                    RowState::Missing => done.inserted += step.count,
                    RowState::Different => done.updated += step.count,
                    RowState::Extra => done.deleted += step.count,
                }
                // Updates are counted in different ways.
                if step.state != RowState::Different && changed != step.count && !has_triggers {
                    return Err(JobError::data(format!(
                        "{} changed {changed} rows instead of {}, so nothing was changed.",
                        step.name(),
                        step.count
                    )));
                }
            }
            if waiting.len() == before {
                return Err(problem.unwrap_or_else(|| JobError::data("Nothing can be changed.")));
            }
            problem = None;
            left = waiting;
        }
        self.look_again(work, steps, has_triggers, done)?;
        for ((table, _), (key, before)) in &keys {
            let after = work.orphans(table, key)?;
            if after > *before {
                return Err(JobError::data(format!(
                    "{} rows of {table} would refer to rows of {} that aren't there. Nothing was \
                     changed.",
                    after - before,
                    key.references
                )));
            }
        }
        for (_, start) in &paused {
            work.run(start)?;
        }
        for step in steps.iter().filter(|step| step.state == RowState::Missing) {
            self.number_on(work, step, done)?;
        }
        Ok(())
    }

    /// Reads what is in the tables now. Without triggers, it must be what was
    /// wanted.
    fn look_again(
        &self,
        work: &Work,
        steps: &[Step],
        has_triggers: bool,
        done: &mut Synced,
    ) -> Result<(), JobError> {
        for step in steps.iter().filter(|step| step.state != RowState::Extra) {
            work.control.progress(|progress| {
                progress.step = format!("Checking {}", step.name());
            });
            let mut others = 0_u64;
            let sql = step.read(&step.columns, false, work.dialect, work.rows);
            work.check(step, sql, &step.columns, |row| {
                others += 1;
                match has_triggers {
                    true => Ok(()),
                    false => Err(JobError::data(format!(
                        "{} isn't what it should be for {} after the change, so nothing was \
                         changed.",
                        step.name(),
                        step.row(row)
                    ))),
                }
            })?;
            if others > 0 {
                done.notes.push(format!(
                    "Triggers changed {others} of the rows of {} once more.",
                    step.name()
                ));
            }
        }
        Ok(())
    }

    fn number_on(&self, work: &Work, step: &Step, done: &mut Synced) -> Result<(), JobError> {
        for column in &step.pair().columns {
            let known = step.details.relation.column(&column.now);
            let is_numbered = known.is_some_and(|known| {
                matches!(
                    known.generated,
                    Generated::IdentityAlways | Generated::IdentityByDefault
                ) || known
                    .default
                    .as_deref()
                    .is_some_and(|text| text.contains("nextval("))
            });
            let Some(sql) = work
                .rows
                .number_on(step.name(), &column.now)
                .filter(|_| is_numbered)
            else {
                continue;
            };
            work.run("savepoint otterbase_step")?;
            match work.control.wait(work.session.fetch(&sql))? {
                Ok(_) => work.run("release savepoint otterbase_step")?,
                Err(error) => {
                    done.notes.push(format!(
                        "New rows of {} can get a number that is taken: {}",
                        step.name(),
                        error.message
                    ));
                    work.run("rollback to savepoint otterbase_step")?
                }
            };
        }
        Ok(())
    }
}
