//! Makes the new tables and sends the rows.

use std::{cell::RefCell, collections::HashMap};

use super::{CopyPlan, OnMisfit, PlannedColumn, PlannedTable};
use crate::{
    Connection, Dialect, Session,
    catalog::ObjectName,
    compare::{
        dialect::RowDialect,
        rows::{Stream, TablePair, compare, open, orphans, prepare, rows},
        value::{Value, fit},
    },
    data::TableDetails,
    dialect::Isolation,
    transfer::{
        Control, ErrorKind, JobError,
        load::{Conflict, Loader, Place, Refused, Rows},
    },
};

/// What a copy did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Copied {
    pub rows: u64,
    /// Rows left out because of a value that doesn't fit.
    pub bad: u64,
    /// The first of them, and why.
    pub examples: Vec<String>,
    /// What the user should know, although it worked.
    pub notes: Vec<String>,
}

const EXAMPLES: usize = 20;

/// The side that gets the rows.
struct Work<'a> {
    plan: &'a CopyPlan,
    session: &'a Session,
    source: &'a Session,
    /// Tables in the file that is written, by where their rows go, and what
    /// `session` calls them. Nobody else can read them now.
    own: HashMap<ObjectName, ObjectName>,
    /// Their rows, from before anything changed.
    kept: RefCell<HashMap<ObjectName, Stream>>,
    control: &'a Control,
    dialect: &'static dyn Dialect,
    rows: &'static dyn RowDialect,
}

/// What a table is called until all rows are in it.
type Places = HashMap<ObjectName, ObjectName>;

impl Work<'_> {
    fn run(&self, sql: &str) -> Result<u64, JobError> {
        Ok(self.control.wait(self.session.fetch(sql))??.affected())
    }

    fn count(&self, sql: &str) -> Result<u64, JobError> {
        let rows = self.control.wait(self.session.fetch(sql))??;
        let count = rows.iter().next().and_then(|row| row.string(0));
        let count = count.and_then(|count| count.parse().ok());
        count.ok_or_else(|| JobError::data("The database didn't count the rows."))
    }

    fn name(&self, name: &ObjectName) -> String {
        self.dialect.qualified_name(&name.schema, &name.name)
    }

    /// The query for all rows of a table.
    fn read(&self, table: &PlannedTable) -> Result<Stream, JobError> {
        let own = self.own.get(&table.to);
        let (session, name) = match own {
            Some(name) => (self.session, name),
            None => (self.source, &table.from),
        };
        let from = session.driver().dialect();
        let from_rows = rows(from)?;
        let columns = table.columns.iter().filter(|column| column.is_copied);
        let read = columns
            .map(|column| from_rows.read(&from.quote_identifier(&column.from), &column.from_shape));
        let sql = format!(
            "select {} from {}",
            read.collect::<Vec<_>>().join(", "),
            from.qualified_name(&name.schema, &name.name)
        );
        let stream = Stream::start(session, sql);
        match own {
            Some(_) => stream.keep(self.control),
            None => Ok(stream),
        }
    }

    /// Puts the rows aside that would be locked, or gone, later on.
    fn keep_own(&self) -> Result<(), JobError> {
        for table in &self.plan.tables {
            if self.own.contains_key(&table.to) {
                self.control
                    .progress(|progress| progress.step = format!("Reading {}", table.from));
                let stream = self.read(table).map_err(|e| e.during(&table.from))?;
                self.kept.borrow_mut().insert(table.to.clone(), stream);
            }
        }
        Ok(())
    }

    /// Reads a table and writes it to `place`.
    fn copy(
        &self,
        table: &PlannedTable,
        place: &ObjectName,
        done: &mut Copied,
    ) -> Result<(), JobError> {
        self.control.progress(|progress| {
            progress.step = format!("Copying {}", table.from);
            progress.rows = 0;
            progress.thousandths = None;
        });
        let columns: Vec<_> = table
            .columns
            .iter()
            .filter(|column| column.is_copied)
            .collect();
        let kept = self.kept.borrow_mut().remove(&table.to);
        let mut stream = match kept {
            Some(stream) => stream,
            None => self.read(table)?,
        };
        let is_always = columns.iter().any(|column| {
            let there = table.relation.column(&column.to);
            there.is_some_and(|there| there.generated == crate::catalog::Generated::IdentityAlways)
        });
        let mut loader = Loader::new(
            self.session,
            self.control,
            Place {
                table: place.clone(),
                columns: columns.iter().map(|column| column.to.clone()).collect(),
                types: columns
                    .iter()
                    .map(|column| column.to_type.clone())
                    .collect(),
                on_conflict: Conflict::Fail,
                overrides_identity: is_always,
                needs_insert: false,
                is_final: table.is_final,
                is_ambiguous: false,
            },
            false,
        )?;
        let key = key(table, &columns);
        let mut bad = Bad {
            count: 0,
            examples: Vec::new(),
        };
        let mut batch = Rows::new(columns.len());
        // Of the rows in the batch, for messages.
        let mut names: Vec<String> = Vec::new();
        let mut number = 0_u64;
        loop {
            let has_row = stream.next(self.control)?;
            if batch.is_full() || !has_row {
                loader.load(&mut batch, &mut |refused: Refused| {
                    bad.add(&table.from, &names[refused.row], &refused.error);
                    Ok(())
                })?;
                names.clear();
                self.control.progress(|progress| {
                    progress.rows = number;
                    let total = table
                        .estimated_rows
                        .filter(|total| *total >= number && *total > 0);
                    progress.thousandths = total.map(|total| (number * 1000 / total) as u16);
                });
            }
            if !has_row {
                break;
            }
            number += 1;
            let name = || {
                let parts = key.iter().map(|ix| {
                    let text = stream.cell(*ix).unwrap_or("NULL");
                    let short: String = text.chars().take(60).collect();
                    format!("{} = {short}", columns[*ix].from)
                });
                match key.is_empty() {
                    true => format!("Row {number}"),
                    false => parts.collect::<Vec<_>>().join(", "),
                }
            };
            let mut problem = None;
            for (ix, column) in columns.iter().enumerate() {
                match Value::of(stream.value(ix)) {
                    None => batch.cell(None),
                    Some(value) => match fit(value, &column.from_shape, &column.to_shape) {
                        Ok(value) => batch.stored_cell(value.cell()),
                        Err(why) => {
                            problem = Some(format!("{} {why}", column.from));
                            break;
                        }
                    },
                }
            }
            match problem {
                Some(problem) => {
                    batch.discard_row();
                    bad.add(&table.from, &name(), &problem);
                }
                None => {
                    names.push(name());
                    batch.end_row(number);
                }
            }
        }
        let written = loader.written();
        if written + bad.count != number {
            return Err(JobError::data(format!(
                "{number} rows were read, but {written} written."
            )));
        }
        done.rows += written;
        done.bad += bad.count;
        let room = EXAMPLES.saturating_sub(done.examples.len());
        done.examples.extend(bad.examples.into_iter().take(room));
        Ok(())
    }

    /// Reads both tables again and compares every value.
    fn verify(
        &self,
        table: &PlannedTable,
        place: &ObjectName,
        bad: u64,
        done: &mut Copied,
    ) -> Result<(), JobError> {
        let copied: Vec<_> = table
            .columns
            .iter()
            .filter(|column| column.is_copied)
            .collect();
        let key = key(table, &copied);
        let is_sorted = key.iter().all(|ix| {
            let column = copied[*ix];
            column.from_shape.has_order() && column.to_shape.has_order()
        });
        if key.is_empty() || !is_sorted || table.keeps_table && !table.empties_table {
            done.notes.push(format!(
                "The rows of {} were counted, but not compared again.",
                table.to
            ));
            return Ok(());
        }
        let own = self.own.get(&table.to);
        let pair = TablePair {
            now: place.clone(),
            wanted: own.unwrap_or(&table.from).clone(),
            key: key.iter().map(|ix| copied[*ix].to.clone()).collect(),
            columns: copied
                .iter()
                .map(|c| (c.to.clone(), c.from.clone()))
                .collect(),
            without: Vec::new(),
        };
        let paired = pair.of_copy(table);
        let wanted = if own.is_some() {
            self.session
        } else {
            self.source
        };
        let diff = compare(paired, self.session, wanted, self.control)
            .map_err(|error| error.during(format!("Comparing {}", table.to)))?;
        match diff.rows.count(None) == bad {
            true => Ok(()),
            false => Err(JobError::data(format!(
                "{} of the rows of {} aren't the same afterwards, so nothing was copied.",
                diff.rows.count(None) - bad,
                table.to
            ))),
        }
    }

    fn all(&self, places: &Places, done: &mut Copied) -> Result<(), JobError> {
        let mut left_out = HashMap::new();
        // Rows can refer to others that only come later. Where the server minds,
        // they are checked afterwards.
        let pause = self.rows.pause_keys();
        let kept = self.plan.tables.iter().filter(|table| table.keeps_table);
        let keys = kept.flat_map(|table| {
            let keys = table.relation.foreign_keys.iter();
            keys.map(|key| (&table.to, key))
        });
        let mut before = Vec::new();
        if let Some((stop, _)) = pause {
            for (table, key) in keys {
                before.push((table, key, self.count(&orphans(table, key, self.dialect))?));
            }
            self.run(stop)?;
        }
        // Other rows are only in the way of those that refer to them.
        for table in self
            .plan
            .tables
            .iter()
            .rev()
            .filter(|table| table.empties_table)
        {
            let name = self.name(&table.to);
            // `truncate` would refuse, or take others along.
            let count = self.run(&format!("delete from {name}"))?;
            if count > 0 {
                done.notes
                    .push(format!("{count} rows of {} were deleted.", table.to));
            }
        }
        for table in &self.plan.tables {
            let place = places.get(&table.to).unwrap_or(&table.to);
            let before = done.bad;
            self.copy(table, place, done)
                .map_err(|error| error.during(&table.from))?;
            left_out.insert(&table.to, done.bad - before);
        }
        if let Some((_, start)) = pause {
            self.run(start)?;
        }
        for (table, key, before) in before {
            // Those of an emptied table are gone.
            let was = self.plan.tables.iter().find(|other| other.to == *table);
            let before = if was.is_some_and(|table| table.empties_table) {
                0
            } else {
                before
            };
            let after = self.count(&orphans(table, key, self.dialect))?;
            if after > before {
                return Err(JobError::data(format!(
                    "{} rows of {table} would refer to rows of {} that aren't there, so nothing \
                     was copied.",
                    after - before,
                    key.references
                )));
            }
        }
        if done.bad > 0 && self.plan.job.on_misfit == OnMisfit::Fail {
            let rows = if done.bad == 1 {
                "row doesn't"
            } else {
                "rows don't"
            };
            let more = if done.bad as usize > done.examples.len() {
                "\n…"
            } else {
                ""
            };
            return Err(JobError::data(format!(
                "{} {rows} fit, so nothing was copied.\n{}{more}",
                done.bad,
                done.examples.join("\n")
            )));
        }
        if self.plan.job.verify {
            for table in &self.plan.tables {
                let place = places.get(&table.to).unwrap_or(&table.to);
                let bad = left_out.get(&table.to).copied().unwrap_or_default();
                self.verify(table, place, bad, done)?;
            }
        }
        Ok(())
    }

    /// Says which rows are in the way of foreign keys, as the database itself
    /// only says that there are some.
    fn check_keys(&self) -> Result<(), JobError> {
        for table in &self.plan.tables {
            for key in &table.relation.foreign_keys {
                let count = self.count(&orphans(&table.to, key, self.dialect))?;
                if count > 0 {
                    let rows = if count == 1 { "row" } else { "rows" };
                    return Err(JobError::data(format!(
                        "{count} {rows} of {} would refer to rows of {} that aren't there, so \
                         nothing was copied.",
                        table.to, key.references
                    )));
                }
            }
        }
        Ok(())
    }

    fn number_on(&self) -> Result<(), JobError> {
        for table in &self.plan.tables {
            for column in &table.numbered {
                if let Some(sql) = self.rows.number_on(&table.to, column) {
                    self.run(&sql).map_err(|error| error.during(&table.to))?;
                }
            }
        }
        Ok(())
    }
}

struct Bad {
    count: u64,
    examples: Vec<String>,
}

impl Bad {
    fn add(&mut self, table: &ObjectName, row: &str, why: &str) {
        self.count += 1;
        if self.examples.len() < EXAMPLES {
            self.examples.push(format!("{table}, {row}: {why}"));
        }
    }
}

/// The places of the columns that find a row, if there are some.
fn key(table: &PlannedTable, columns: &[&PlannedColumn]) -> Vec<usize> {
    let keys = table.relation.constraints.iter().filter(|constraint| {
        matches!(
            constraint.kind,
            crate::catalog::ConstraintKind::PrimaryKey | crate::catalog::ConstraintKind::Unique
        )
    });
    let mut keys: Vec<_> = keys.collect();
    keys.sort_by_key(|key| key.kind != crate::catalog::ConstraintKind::PrimaryKey);
    let places = |names: &Vec<String>| {
        let place = |name: &String| {
            let is_filled = table
                .relation
                .column(name)
                .is_some_and(|column| !column.nullable);
            columns
                .iter()
                .position(|column| column.to == *name && is_filled)
        };
        names.iter().map(place).collect::<Option<Vec<_>>>()
    };
    let mut found = keys.iter().filter_map(|key| places(&key.columns));
    let own = |details: &TableDetails| details.keys.iter().find_map(places);
    found
        .find(|key| !key.is_empty())
        .or_else(|| table.details.as_ref().and_then(own))
        .unwrap_or_default()
}

impl CopyPlan {
    /// `from` gives the rows, `to` gets them.
    pub fn run(
        &self,
        from: &Connection,
        to: &Connection,
        control: &Control,
    ) -> Result<Copied, JobError> {
        let dialect = to.dialect();
        let session = open(to, control)?;
        let own: HashMap<_, _> = self
            .tables
            .iter()
            .filter_map(|table| {
                let schema = to.same_file(from, &table.from.schema)?;
                Some((
                    table.to.clone(),
                    ObjectName::new(schema, table.from.name.clone()),
                ))
            })
            .collect();
        let is_own = own.len() == self.tables.len();
        let source = match is_own {
            true => session.clone(),
            false => open(from, control)?,
        };
        let key_bytes = u64::from(u16::MAX);
        prepare(&source, key_bytes, control)?;
        prepare(&session, key_bytes, control)?;
        let work = Work {
            plan: self,
            session: &session,
            source: &source,
            own,
            kept: RefCell::default(),
            control,
            dialect,
            rows: rows(dialect)?,
        };
        if let Some(strict) = work.rows.strict() {
            work.run(strict)?;
        }
        if !is_own {
            let begin = from.dialect().begin(Isolation::RepeatableRead);
            control.wait(source.fetch(&begin))??;
        }
        let mut done = Copied::default();
        match self.is_one_transaction {
            true => self.at_once(&work, &mut done)?,
            false => self.aside(&work, to, &mut done)?,
        }
        Ok(done)
    }

    /// All in one transaction, so that an error takes back everything.
    fn at_once(&self, work: &Work, done: &mut Copied) -> Result<(), JobError> {
        let (before, after) = self.create(work.dialect);
        work.run(work.dialect.begin_writing())?;
        let mut checks_keys = false;
        if let Some((defer, is_on)) = work.rows.defer_keys() {
            work.run(defer)?;
            checks_keys = work.count(is_on)? == 1;
        }
        work.keep_own()?;
        for table in self.tables.iter().rev().filter(|table| table.drops_table) {
            work.run(&format!("DROP TABLE {}", work.name(&table.to)))
                .map_err(|error| error.during(&table.to))?;
        }
        for step in &before {
            work.run(&step.sql)
                .map_err(|error| error.during(&step.object.name))?;
        }
        work.all(&Places::new(), done)?;
        work.control
            .progress(|progress| progress.step = "Adding indexes and foreign keys".into());
        for step in &after {
            work.run(&step.sql)
                .map_err(|error| error.during(&step.object.name))?;
        }
        work.number_on()?;
        if checks_keys {
            work.check_keys()?;
        }
        work.run("commit")?;
        Ok(())
    }

    /// Where every change of a table is final at once: the rows go into tables
    /// with other names, which only take their place when all is well.
    fn aside(&self, work: &Work, to: &Connection, done: &mut Copied) -> Result<(), JobError> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let mut places = Places::new();
        let mut plan = self.clone();
        for (ix, table) in plan.tables.iter_mut().enumerate() {
            if !table.keeps_table {
                let name = format!("otterbase_copy_{}_{ix}", &id[..12]);
                let aside = ObjectName::new(table.to.schema.clone(), name);
                places.insert(table.to.clone(), aside.clone());
                table.relation.name.clone_from(&aside.name);
                table.to = aside;
            }
        }
        let (before, _) = plan.create(work.dialect);
        let (_, after) = self.create(work.dialect);
        let result = self.fill_aside(work, &before, &places, done);
        if let Err(error) = result {
            let mut names: Vec<_> = places.values().collect();
            names.sort();
            let list: Vec<_> = names.iter().map(|name| work.name(name)).collect();
            if list.is_empty() {
                return Err(error);
            }
            // Also if the job was cancelled, so this doesn't ask. The copy's own
            // transaction would lock the tables.
            let (owned, session) = (to.clone(), work.session.clone());
            let dropped = to.spawn(async move {
                let session = match session.fetch("rollback").await {
                    Ok(_) => session,
                    Err(_) => owned.new_session().await.ok()?,
                };
                let sql = format!("drop table if exists {}", list.join(", "));
                session.fetch(&sql).await.ok()
            });
            if let Ok(Some(_)) = dropped.recv_blocking() {
                return Err(error);
            }
            let names: Vec<_> = names.iter().map(ToString::to_string).collect();
            return Err(JobError::new(
                error.kind,
                format!(
                    "{}\nThese tables couldn't be dropped again: {}",
                    error.message,
                    names.join(", ")
                ),
            ));
        }
        // From here on, all rows are there.
        let failed = |error: JobError, what: &str| {
            let mut names: Vec<_> = places.values().map(ObjectName::to_string).collect();
            names.sort();
            JobError::new(
                error.kind,
                format!(
                    "{what}: {} The copied rows are in {}.",
                    error.message,
                    names.join(", ")
                ),
            )
        };
        let pause = work.rows.pause_keys();
        if let Some((stop, _)) = pause {
            work.run(stop)?;
        }
        for table in &self.tables {
            let Some(aside) = places.get(&table.to) else {
                continue;
            };
            let (old, new) = (work.name(&table.to), work.name(aside));
            // Both at once, so that nobody finds the table missing.
            let was = ObjectName::new(table.to.schema.clone(), format!("{}_old", aside.name));
            let was = work.name(&was);
            let swap = match table.drops_table {
                true => format!("rename table {old} to {was}, {new} to {old}"),
                false => format!("rename table {new} to {old}"),
            };
            work.run(&swap)
                .map_err(|error| failed(error, "The new table can't take its place"))?;
            if table.drops_table {
                work.run(&format!("drop table {was}"))?;
            }
        }
        if let Some((_, start)) = pause {
            work.run(start)?;
        }
        work.control
            .progress(|progress| progress.step = "Adding foreign keys".into());
        for step in &after {
            if let Err(error) = work.run(&step.sql) {
                if error.kind == ErrorKind::Cancelled {
                    return Err(error);
                }
                let what = step.object.detail.as_deref().unwrap_or_default();
                done.notes.push(format!(
                    "{what} of {} couldn't be added: {}",
                    step.object.name, error.message
                ));
            }
        }
        work.number_on()
    }

    fn fill_aside(
        &self,
        work: &Work,
        before: &[crate::ddl::Step],
        places: &Places,
        done: &mut Copied,
    ) -> Result<(), JobError> {
        for step in before {
            work.run(&step.sql)
                .map_err(|error| error.during(&step.object.name))?;
        }
        work.run(&work.dialect.begin(Isolation::Default))?;
        work.all(places, done)?;
        work.run("commit")?;
        Ok(())
    }
}
