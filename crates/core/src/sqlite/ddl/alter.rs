//! Turns one state of a schema into another.
//!
//! `alter table` can do little: give other names, and add or drop simple
//! columns and checks. Everything else needs a new table with the rows of the
//! old one, by the procedure of <https://sqlite.org/lang_altertable.html>:
//! foreign keys are off, so that dropping the old table deletes no rows that
//! refer to it, everything happens in one transaction, and indexes and
//! triggers are created again. The old table gets another name in between
//! rather than the new one, because then the definition stays word for word
//! what it should be. `legacy_alter_table` keeps SQLite from changing
//! whatever refers to it along with it.

use std::collections::BTreeSet;

use super::{
    Dialect as _, SqliteDialect, objects,
    rename::{Own, rename},
    scratch::Scratch,
    text,
};
use crate::{
    catalog::*,
    ddl::{Change, Plan, PlanStep, Renames, Warning},
    sqlite::{
        definition::{Rule, TableText, same_sql, structure_mentions},
        introspect::{STRICT, WITHOUT_ROWID, quoted_list, structure},
        value::Affinity,
    },
};

/// Where the numbers of violated foreign keys are kept meanwhile.
const BEFORE: &str = "temp.otterbase_before";

/// `None` if there is something to change that can't be.
pub fn alter(change: Change<'_>) -> Option<Plan> {
    let mut steps = Vec::new();
    let mut needs_keys_off = false;
    for to in &change.to.schemas {
        if !to.loaded {
            continue;
        }
        // Nothing can create one but `attach`, so it is there but empty.
        let none = std::sync::Arc::new(Schema {
            name: to.name.clone(),
            loaded: true,
            ..Schema::default()
        });
        let from = change.from.schema(&to.name).unwrap_or(&none);
        if !from.loaded {
            continue;
        }
        let work = Work::new(from, to, change.renames);
        let (own, rebuilds) = work.run()?;
        steps.extend(own);
        needs_keys_off |= rebuilds;
    }
    Some(finish(steps, needs_keys_off))
}

fn session(sql: &str) -> PlanStep {
    PlanStep::new(ObjectRef::schema(objects::MAIN), sql).session()
}

/// With what has to be set up if a table is dropped that others refer to.
pub fn finish(mut steps: Vec<PlanStep>, keys_off: bool) -> Plan {
    if keys_off {
        steps.insert(0, session("PRAGMA foreign_keys = OFF").alone());
        // The setting changes nothing within a transaction, and then the rest
        // would delete rows.
        let guard = "SELECT 1 FROM pragma_foreign_keys \
                     WHERE abs(-9223372036854775807 * foreign_keys - 1) = 0";
        let message = "Foreign keys couldn't be switched off for this.";
        steps.insert(1, session(guard).must_be_empty(message));
        steps.push(session("PRAGMA foreign_keys = ON").alone());
    }
    Plan {
        steps,
        delimiter: None,
    }
}

struct Work<'a> {
    to: &'a Schema,
    name: String,
    /// Follows every step, so that it always has what the file will have.
    scratch: Option<Scratch>,
    /// What there is once everything has its new name.
    now: Schema,
    steps: Vec<PlanStep>,
    rebuilds: bool,
    /// What didn't work before.
    broken: Option<String>,
    /// Tables whose foreign keys have to be as good as before.
    checked: Vec<String>,
}

impl<'a> Work<'a> {
    fn new(from: &Schema, to: &'a Schema, renames: &Renames) -> Self {
        let mut work = Self {
            to,
            name: to.name.clone(),
            scratch: Scratch::new(from),
            now: from.clone(),
            steps: Vec::new(),
            rebuilds: false,
            broken: None,
            checked: Vec::new(),
        };
        work.broken = work.scratch.as_ref().and_then(Scratch::broken);
        let own = Own::new(renames, &from.name);
        for (object, sql) in own.statements(from) {
            work.push(PlanStep::new(object, sql));
        }
        if !own.is_empty() {
            let read = work.scratch.as_ref().and_then(Scratch::read);
            work.now = match read {
                Some(mut read) => {
                    keep_unread(&mut read, from);
                    read
                }
                None => {
                    let catalog = Catalog {
                        schemas: vec![from.clone().into()],
                        server: None,
                    };
                    let renamed = rename(&catalog, renames);
                    renamed
                        .schemas
                        .first()
                        .map_or_else(|| from.clone(), |s| (**s).clone())
                }
            };
        }
        work
    }

    fn push(&mut self, step: PlanStep) {
        if let Some(scratch) = &self.scratch
            && scratch.run(&step.step.sql).is_err()
        {
            // It can't follow any longer. The file itself will say why.
            self.scratch = None;
        }
        self.steps.push(step);
    }

    fn sql(&self, name: &str) -> String {
        objects::name(&self.name, name)
    }

    fn object(&self, relation: &Relation) -> ObjectRef {
        let name = ObjectName::new(self.name.clone(), relation.name.clone());
        ObjectRef::new(ObjectKind::Relation(relation.kind), name)
    }

    fn drop_part(&mut self, relation: &Relation, kind: ObjectKind, part: &str) {
        let object = objects::part(&self.name, relation, kind, part);
        let sql = objects::drop(&object);
        self.push(PlanStep::new(object, sql));
    }

    fn run(mut self) -> Option<(Vec<PlanStep>, bool)> {
        let is_own = |relation: &&Relation| relation.extension.is_none();
        let now = self.now.clone();
        let to = self.to;
        let is_view = |relation: &Relation| relation.kind != RelationKind::Table;
        let new_view = |old: &Relation| {
            let new = to.relation(&old.name).filter(|new| is_view(new));
            new.filter(|new| {
                let sql = |view: &Relation| objects::create_relation("v", view);
                same_sql(&sql(old), &sql(new))
            })
        };
        // Before the tables they need. Their triggers go with them.
        for view in now.relations.iter().filter(is_own).filter(|r| is_view(r)) {
            if new_view(view).is_none() {
                let object = self.object(view);
                let sql = objects::drop(&object);
                self.push(PlanStep::new(object, sql));
            }
        }
        self.drop_tables(&now);
        let mut triggers = Vec::new();
        for table in to.relations.iter().filter(is_own).filter(|r| !is_view(r)) {
            let old = now.relation(&table.name).filter(|old| !is_view(old));
            let recreated = match old {
                Some(old) => self.table(&now, old, table)?,
                None => {
                    let mut steps = objects::create(&self.name, table);
                    steps.retain(|step| step.object.kind != ObjectKind::Trigger);
                    for step in steps {
                        self.push(PlanStep::new(step.object, step.sql));
                    }
                    true
                }
            };
            triggers.extend(self.triggers(old, table, recreated));
        }
        for view in to.relations.iter().filter(is_own).filter(|r| is_view(r)) {
            let old = now
                .relation(&view.name)
                .filter(|old| new_view(old).is_some());
            if old.is_none() {
                let sql = objects::create_relation(&self.sql(&view.name), view);
                self.push(PlanStep::new(self.object(view), sql));
            }
            triggers.extend(self.triggers(old, view, old.is_none()));
        }
        for step in triggers {
            self.push(step);
        }
        self.check_foreign_keys(&now);
        let broken = self.scratch.as_ref().and_then(Scratch::broken);
        if let (None, Some(error)) = (&self.broken, broken)
            && let Some(step) = self.steps.iter_mut().rev().find(|step| !step.session)
        {
            let text = format!("Something that uses this doesn't work afterwards: {error}.");
            step.warnings.push(Warning::MayFail(text));
        }
        Some((self.steps, self.rebuilds))
    }

    /// Drops the triggers that change or go, unless they are gone already, and
    /// returns the steps that create those that are missing then.
    fn triggers(&mut self, old: Option<&Relation>, new: &Relation, all: bool) -> Vec<PlanStep> {
        let mut steps = Vec::new();
        let before = old.map_or(&[][..], |old| &old.triggers);
        let same =
            |a: &Trigger, b: &Trigger| a.name == b.name && same_sql(&a.definition, &b.definition);
        for trigger in before {
            if !all && !new.triggers.iter().any(|other| same(trigger, other)) {
                self.drop_part(new, ObjectKind::Trigger, &trigger.name);
            }
        }
        for trigger in &new.triggers {
            let known = before.iter().find(|other| same(trigger, other));
            if known.is_none() || all {
                let object = objects::part(&self.name, new, ObjectKind::Trigger, &trigger.name);
                let sql = &known.unwrap_or(trigger).definition;
                let sql = objects::definition(sql, &trigger.name, &self.name);
                steps.push(PlanStep::new(object, sql));
            }
        }
        steps
    }

    /// Those that others refer to go last.
    fn drop_tables(&mut self, now: &Schema) {
        let is_gone = |table: &&Relation| {
            table.kind == RelationKind::Table
                && table.extension.is_none()
                && self
                    .to
                    .relation(&table.name)
                    .is_none_or(|new| new.kind != table.kind)
        };
        let mut gone: Vec<&Relation> = now.relations.iter().filter(is_gone).collect();
        while !gone.is_empty() {
            let refers = |table: &Relation, to: &Relation| {
                let mut keys = table.foreign_keys.iter();
                table.name != to.name
                    && keys.any(|key| key.references.name.eq_ignore_ascii_case(&to.name))
            };
            let free = gone
                .iter()
                .position(|table| !gone.iter().any(|other| refers(other, table)));
            let table = gone.remove(free.unwrap_or(0));
            // With foreign keys on, this could delete rows of tables that stay.
            let mut all = now.relations.iter().chain(&self.to.relations);
            let is_needed = all.any(|other| {
                let mut keys = other.foreign_keys.iter();
                keys.any(|key| key.references.name.eq_ignore_ascii_case(&table.name))
            });
            if is_needed {
                let first = !self.rebuilds;
                self.rebuilds = true;
                self.watch_foreign_keys(now, table, first);
            }
            let object = self.object(table);
            let sql = objects::drop(&object);
            let lost = Warning::LosesData("Everything in it is gone.".into());
            self.push(PlanStep::new(object, sql).warn(lost));
        }
    }

    /// Whether the table was made anew, and its triggers with it.
    fn table(&mut self, now: &Schema, old: &Relation, new: &Relation) -> Option<bool> {
        let is_known = old.access_method.is_none()
            && old
                .source
                .as_deref()
                .is_some_and(|sql| structure(&old.name, sql).is_some());
        let wanted = match is_known {
            true => Some(text::create(&self.sql(&new.name), &with_source(new, old))),
            // Nothing can be changed about it but its name.
            false if is_same_shape(old, new) => None,
            false => return None,
        };
        let is_same = |wanted: &String, table: &Relation| {
            let sql = table.source.as_deref().unwrap_or_default();
            same_sql(&objects::renamed(wanted, "t"), &objects::renamed(sql, "t"))
        };
        let wanted = wanted.filter(|wanted| !is_same(wanted, old));

        let own = |table: &Relation| -> Vec<Index> {
            table
                .indexes
                .iter()
                .filter(|index| !index.constraint)
                .cloned()
                .collect()
        };
        let (before, after) = (own(old), own(new));
        let same =
            |a: &Index, b: &Index| a.name == b.name && same_sql(&a.definition, &b.definition);
        for index in &before {
            if !after.iter().any(|other| same(index, other)) {
                self.drop_part(old, ObjectKind::Index, &index.name);
            }
        }
        let mut is_new = false;
        if let Some(wanted) = wanted
            && !self.native(old, new, |table| {
                is_same(&text::create("t", &with_source(new, table)), table)
            })
        {
            self.rebuild(now, old, new, wanted);
            is_new = true;
        }
        for index in &after {
            let known = before.iter().find(|other| same(index, other));
            if known.is_some() && !is_new {
                continue;
            }
            let object = objects::part(&self.name, new, ObjectKind::Index, &index.name);
            let sql = &known.unwrap_or(index).definition;
            let sql = objects::definition(sql, &index.name, &self.name);
            let mut step = PlanStep::new(object, sql);
            if index.unique && known.is_none() {
                step = step.warn(Warning::MayFail(
                    "Fails if rows have the same values.".into(),
                ));
            }
            self.push(step);
        }
        if is_new && old.estimated_rows.is_some() {
            // What the planner knew about it went with the old table.
            let sql = format!("ANALYZE {}", self.sql(&new.name));
            self.push(PlanStep::new(self.object(new), sql));
        }
        Some(is_new)
    }

    /// Lets SQLite change the table where it can. `is_done` tells whether
    /// nothing is left to do.
    fn native(
        &mut self,
        old: &Relation,
        new: &Relation,
        is_done: impl Fn(&Relation) -> bool,
    ) -> bool {
        let table = format!("ALTER TABLE {}", self.sql(&new.name));
        let identifier = |name: &str| SqliteDialect.identifier(name);
        let mut steps = Vec::new();
        let mut add = |sql: String, warning: Option<Warning>| {
            let mut step = PlanStep::new(self.object(new), sql);
            step.warnings.extend(warning);
            steps.push(step);
        };
        let has = |table: &Relation, constraint: &Constraint| {
            table.constraints.iter().any(|other| {
                (&other.name, other.kind) == (&constraint.name, constraint.kind)
                    && same_sql(&other.definition, &constraint.definition)
            })
        };
        let is_check =
            |c: &&Constraint| c.kind == ConstraintKind::Check && !c.unnamed && !c.name.is_empty();
        for check in old
            .constraints
            .iter()
            .filter(is_check)
            .filter(|c| !has(new, c))
        {
            add(
                format!("{table} DROP CONSTRAINT {}", identifier(&check.name)),
                None,
            );
        }
        for column in old.columns.iter().filter(|c| new.column(&c.name).is_none()) {
            let lost = format!("The values of {} are gone.", column.name);
            add(
                format!("{table} DROP COLUMN {}", identifier(&column.name)),
                Some(Warning::LosesData(lost)),
            );
        }
        for column in &new.columns {
            let Some(before) = old.column(&column.name) else {
                let has_value = column.default.as_deref().is_none_or(text::is_constant);
                let is_null = column
                    .default
                    .as_deref()
                    .is_none_or(|text| text.trim().eq_ignore_ascii_case("null"));
                if !has_value || !column.nullable && is_null {
                    return false;
                }
                add(
                    format!("{table} ADD COLUMN {}", text::column(Some(new), column)),
                    None,
                );
                continue;
            };
            let (was, is) = (
                text::is_not_null(old, before),
                text::is_not_null(new, column),
            );
            if was != is {
                let name = identifier(&column.name);
                let word = if is { "SET" } else { "DROP" };
                let warning = is.then(|| without_value(&column.name));
                add(
                    format!("{table} ALTER COLUMN {name} {word} NOT NULL"),
                    warning,
                );
            }
        }
        for check in new
            .constraints
            .iter()
            .filter(is_check)
            .filter(|c| !has(old, c))
        {
            let sql = format!(
                "{table} ADD CONSTRAINT {} {}",
                identifier(&check.name),
                check.definition
            );
            add(sql, Some(Warning::MayFail(unmet(&check.name))));
        }
        let Some(scratch) = &self.scratch else {
            return false;
        };
        let statements: Vec<_> = steps.iter().map(|step| step.step.sql.clone()).collect();
        let is_done = scratch.attempt(&statements, |schema| {
            schema.relation(&new.name).is_some_and(is_done)
        });
        if is_done {
            self.steps.extend(steps);
        }
        is_done
    }

    fn rebuild(&mut self, now: &Schema, old: &Relation, new: &Relation, wanted: String) {
        let first = !self.rebuilds;
        self.rebuilds = true;
        self.watch_foreign_keys(now, new, first);
        let object = self.object(new);
        let table = self.sql(&new.name);
        let between = free_name(now, self.to, &new.name);
        let there = self.sql(&between);
        let step = |sql: String| PlanStep::new(object.clone(), sql);

        // Columns are the same on both sides from here on.
        let mut columns: Vec<(String, String)> = Vec::new();
        let free = |table: &Relation| {
            let names = ["rowid", "_rowid_", "oid"].into_iter();
            let mut names = names.filter(|name| {
                !table
                    .columns
                    .iter()
                    .any(|column| column.name.eq_ignore_ascii_case(name))
            });
            names
                .next()
                .filter(|_| !text::has_option(table, WITHOUT_ROWID))
        };
        let alias = text::alias(new).map(|column| column.name.clone());
        let has_alias = alias
            .as_ref()
            .is_some_and(|name| old.column(name).is_some());
        if let (Some(from), false) = (free(old), has_alias)
            && let Some(to) = alias.or_else(|| free(new).map(str::to_owned))
        {
            columns.push((to, from.to_owned()));
        }
        for column in new
            .columns
            .iter()
            .filter(|column| !text::is_computed(column))
        {
            if old.column(&column.name).is_some() {
                columns.push((column.name.clone(), column.name.clone()));
            }
        }
        // The order that the rows have on disk. New rowids follow it.
        let order = match (free(old), old.primary_key()) {
            (Some(rowid), _) => rowid.to_owned(),
            (None, Some(key)) if text::has_option(old, WITHOUT_ROWID) => quoted_list(&key.columns),
            _ => String::new(),
        };
        let order = match order.is_empty() {
            true => order,
            false => format!("\nORDER BY {order}"),
        };
        if columns.is_empty() {
            let lost = Warning::LosesData("All rows are gone, as no column stays.".into());
            self.push(step(format!("DROP TABLE {table}")).warn(lost));
            return self.push(step(wanted));
        }
        let into: Vec<_> = columns.iter().map(|(to, _)| to.clone()).collect();
        let from: Vec<_> = columns.iter().map(|(_, from)| from.clone()).collect();
        let counts = |table: &Relation| {
            let mut columns = table.columns.iter();
            columns.any(|column| column.generated == Generated::IdentityByDefault)
        };
        let keeps_count = counts(old) && counts(new);
        let sequence = self.sql("sqlite_sequence");
        let literal = |name: &str| SqliteDialect.quote_literal(name);

        // A definition that names its own table can't get another name while
        // others stay as they are. The rows then go into a plain table first.
        let names_itself = |table: &Relation| {
            let sql = table.source.as_deref().unwrap_or_default();
            structure_mentions(sql, &table.name)
        };
        let read: Vec<String>;
        let read_order;
        if names_itself(old) {
            read_order = "\nORDER BY rowid".to_owned();
            read = (1..=columns.len()).map(|ix| format!("c{ix}")).collect();
            self.push(step(format!("CREATE TABLE {there} ({})", read.join(", "))));
            self.push(step(format!(
                "INSERT INTO {there}\nSELECT {}\nFROM {table}{order}",
                quoted_list(&from)
            )));
            self.push(step(same_count(&table, &there)).must_be_empty(MISSING));
            if keeps_count {
                self.push(step(format!(
                    "INSERT INTO {sequence} (name, seq)\n\
                     SELECT {}, seq FROM {sequence} WHERE name = {}",
                    literal(&between),
                    literal(&new.name)
                )));
            }
            self.push(step(format!("DROP TABLE {table}")));
        } else {
            read = from;
            read_order = order;
            self.push(session("PRAGMA legacy_alter_table = ON"));
            self.push(step(format!(
                "ALTER TABLE {table} RENAME TO {}",
                SqliteDialect.identifier(&between)
            )));
            self.push(session("PRAGMA legacy_alter_table = OFF"));
        }
        self.push(step(wanted));
        let sql = format!(
            "INSERT OR ABORT INTO {table} ({})\nSELECT {}\nFROM {there}{read_order}",
            quoted_list(&into),
            quoted_list(&read)
        );
        let mut copy = step(sql).warn(Warning::Rewrites);
        copy.warnings.extend(copy_warnings(old, new));
        self.push(copy);
        self.push(step(same_count(&there, &table)).must_be_empty(MISSING));
        if keeps_count {
            // A table that is empty has no number yet.
            self.push(step(format!(
                "DELETE FROM {sequence} WHERE name = {}",
                literal(&new.name)
            )));
            self.push(step(format!(
                "UPDATE {sequence} SET name = {} WHERE name = {}",
                literal(&new.name),
                literal(&between)
            )));
        }
        self.push(step(format!("DROP TABLE {there}")));
    }

    /// Remembers how many references lead nowhere before anything changes.
    fn watch_foreign_keys(&mut self, now: &Schema, table: &Relation, first: bool) {
        let refers = |other: &Relation| {
            other.name == table.name && !table.foreign_keys.is_empty()
                || other
                    .foreign_keys
                    .iter()
                    .any(|key| key.references.name.eq_ignore_ascii_case(&table.name))
        };
        let new: Vec<String> = now
            .relations
            .iter()
            .filter(|other| refers(other) && is_sound(now, other))
            .filter(|other| self.to.relation(&other.name).is_some())
            .map(|other| other.name.clone())
            .filter(|name| !self.checked.contains(name))
            .collect();
        if first {
            self.push(session(&format!(
                "CREATE TEMP TABLE {} (child, violations)",
                BEFORE.trim_start_matches("temp.")
            )));
        }
        for name in &new {
            let sql = format!("INSERT INTO {BEFORE}\n{}", violations(&self.name, name));
            self.push(session(&sql));
        }
        self.checked.extend(new);
    }

    fn check_foreign_keys(&mut self, now: &Schema) {
        if !self.rebuilds {
            return;
        }
        for name in std::mem::take(&mut self.checked) {
            if self.to.relation(&name).is_none() || now.relation(&name).is_none() {
                continue;
            }
            let sql = format!(
                "SELECT child, violations FROM ({})\nWHERE violations > \
                 (SELECT violations FROM {BEFORE} WHERE child = {})",
                violations(&self.name, &name),
                SqliteDialect.quote_literal(&name)
            );
            let message = format!("Rows of {name} would refer to rows that aren't there.");
            let mut step = session(&sql).must_be_empty(message);
            if self
                .to
                .relation(&name)
                .is_some_and(|table| !is_sound(self.to, table))
            {
                step = step.warn(Warning::MayFail(format!(
                    "Fails because {name} refers to columns that aren't a key any longer."
                )));
            }
            self.push(step);
        }
        self.push(session(&format!("DROP TABLE {BEFORE}")));
    }
}

const MISSING: &str = "Not all rows were copied.";

fn same_count(a: &str, b: &str) -> String {
    format!("SELECT 1 WHERE (SELECT count(*) FROM {a}) <> (SELECT count(*) FROM {b})")
}

fn violations(schema: &str, table: &str) -> String {
    let (schema, table) = (
        SqliteDialect.quote_literal(schema),
        SqliteDialect.quote_literal(table),
    );
    format!(
        "SELECT {table} AS child, count(*) AS violations \
         FROM pragma_foreign_key_check({table}, {schema})"
    )
}

/// Whether the foreign keys of a table can be checked. SQLite refuses to if
/// what they refer to isn't unique.
fn is_sound(schema: &Schema, table: &Relation) -> bool {
    table.foreign_keys.iter().all(|key| {
        let Some(parent) = schema.relation(&key.references.name) else {
            return true;
        };
        let wanted = &key.referenced_columns;
        !wanted.is_empty()
            && parent.indexes.iter().any(|index| {
                let is_wanted =
                    |name: &Option<String>| name.as_ref().is_some_and(|name| wanted.contains(name));
                index.unique
                    && index.predicate.is_none()
                    && index.columns.len() == wanted.len()
                    && index.columns.iter().all(is_wanted)
            })
    })
}

fn free_name(now: &Schema, to: &Schema, table: &str) -> String {
    let is_taken = |name: &String| {
        let mut all = now.relations.iter().chain(&to.relations);
        all.any(|other| other.name.eq_ignore_ascii_case(name))
    };
    let mut name = format!("otterbase_old_{table}");
    while is_taken(&name) {
        name.push('_');
    }
    name
}

/// The table with the words that `old` is written in.
fn with_source(table: &Relation, old: &Relation) -> Relation {
    Relation {
        source: old.source.clone(),
        name: old.name.clone(),
        ..table.clone()
    }
}

/// What columns do about rows without a value, where that isn't the usual. Only
/// the text of a table says so.
pub fn conflicts(table: &Relation) -> BTreeSet<(String, String)> {
    let source = table.source.as_deref().unwrap_or_default();
    let read = TableText::read(source);
    let columns = read.iter().flat_map(|read| &read.columns);
    let found = columns.flat_map(|column| {
        let rules = column
            .parts
            .iter()
            .filter(|part| part.rule == Rule::NotNull);
        let words = rules.filter_map(|part| part.conflict.as_ref());
        words.map(|word| (column.name.to_ascii_lowercase(), word.to_ascii_lowercase()))
    });
    found.filter(|(_, word)| word != "abort").collect()
}

/// Whether nothing would be done to make one like the other.
pub fn is_same(old: &Relation, new: &Relation) -> bool {
    let is_all = |old: &[(&str, &str)], new: &[(&str, &str)]| {
        let has = |all: &[(&str, &str)], one: &(&str, &str)| {
            all.iter()
                .any(|other| other.0 == one.0 && same_sql(other.1, one.1))
        };
        old.len() == new.len() && old.iter().all(|one| has(new, one))
    };
    fn triggers(relation: &Relation) -> Vec<(&str, &str)> {
        let all = relation.triggers.iter();
        all.map(|trigger| (&*trigger.name, &*trigger.definition))
            .collect()
    }
    fn indexes(relation: &Relation) -> Vec<(&str, &str)> {
        let own = relation.indexes.iter().filter(|index| !index.constraint);
        own.map(|index| (&*index.name, &*index.definition))
            .collect()
    }
    if old.kind != new.kind || !is_all(&triggers(old), &triggers(new)) {
        return false;
    }
    if old.kind != RelationKind::Table {
        let sql = |view: &Relation| objects::create_relation("v", view);
        return same_sql(&sql(old), &sql(new));
    }
    let known = old
        .source
        .as_deref()
        .filter(|sql| old.access_method.is_none() && structure(&old.name, sql).is_some());
    let is_table = match known {
        Some(sql) => {
            let wanted = text::create("t", &with_source(new, old));
            same_sql(&wanted, &objects::renamed(sql, "t"))
        }
        None => is_same_shape(old, new),
    };
    is_table && is_all(&indexes(old), &indexes(new))
}

/// For tables that can't be read in full.
fn is_same_shape(old: &Relation, new: &Relation) -> bool {
    let columns = |table: &Relation| -> Vec<_> {
        let own = table.columns.iter();
        own.map(|c| {
            (
                c.name.clone(),
                c.type_name.clone(),
                c.nullable,
                c.default.clone(),
            )
        })
        .collect()
    };
    columns(old) == columns(new)
        && old.constraints == new.constraints
        && old.foreign_keys == new.foreign_keys
        && old.options == new.options
        && old.access_method == new.access_method
}

fn without_value(column: &str) -> Warning {
    Warning::MayFail(format!("Fails if a row has no value for {column}."))
}

fn unmet(check: &str) -> String {
    match check.is_empty() {
        true => "Fails if a row doesn't meet the check.".into(),
        false => format!("Fails if a row doesn't meet {check}."),
    }
}

/// What can be lost or go wrong when the rows move.
fn copy_warnings(old: &Relation, new: &Relation) -> Vec<Warning> {
    let mut warnings = Vec::new();
    for column in old.columns.iter().filter(|c| new.column(&c.name).is_none()) {
        let text = format!("The values of {} are gone.", column.name);
        warnings.push(Warning::LosesData(text));
    }
    let is_strict = |table: &Relation| text::has_option(table, STRICT);
    for column in &new.columns {
        let name = &column.name;
        let is_required = text::is_not_null(new, column) || {
            let is_key = new
                .primary_key()
                .is_some_and(|key| key.columns.contains(name));
            is_key && !column.nullable && text::alias(new).is_none()
        };
        let Some(before) = old.column(name) else {
            if is_required && column.default.is_none() && !text::is_computed(column) {
                let text = format!("Fails if there are rows, as {name} has no value for them.");
                warnings.push(Warning::MayFail(text));
            }
            continue;
        };
        if text::is_computed(column) && !text::is_computed(before) {
            let text = format!("The values of {name} are gone, as it is computed from now on.");
            warnings.push(Warning::LosesData(text));
            continue;
        }
        if is_required && before.nullable {
            warnings.push(without_value(name));
        }
        let (was, is) = (
            Affinity::of(&before.type_name),
            Affinity::of(&column.type_name),
        );
        if was != is && !text::is_computed(column) {
            if is.is_number() && !was.is_number() {
                let text = format!(
                    "Text in {name} that looks like a number becomes one, so 007 is 7 afterwards."
                );
                warnings.push(Warning::LosesData(text));
            } else if is == Affinity::Text {
                let text = format!("Numbers in {name} become text.");
                warnings.push(Warning::Note(text));
            } else if is == Affinity::Real {
                let text = format!("Large whole numbers in {name} are rounded.");
                warnings.push(Warning::LosesData(text));
            }
        }
    }
    if is_strict(new)
        && (!is_strict(old)
            || new.columns.iter().any(|column| {
                let before = old.column(&column.name);
                before
                    .is_some_and(|before| !before.type_name.eq_ignore_ascii_case(&column.type_name))
            }))
    {
        let text = "Fails if a value doesn't fit the type of its column.";
        warnings.push(Warning::MayFail(text.into()));
    }
    let is_there = |constraint: &Constraint| {
        old.constraints.iter().any(|other| {
            other.kind == constraint.kind && same_sql(&other.definition, &constraint.definition)
        })
    };
    for constraint in new
        .constraints
        .iter()
        .filter(|constraint| !is_there(constraint))
    {
        warnings.push(Warning::MayFail(match constraint.kind {
            ConstraintKind::Check => match constraint.unnamed {
                true => unmet(""),
                false => unmet(&constraint.name),
            },
            _ => format!(
                "Fails if rows have the same values in {}.",
                constraint.columns.join(", ")
            ),
        }));
    }
    let new_key = |key: &&ForeignKey| {
        !old.foreign_keys
            .iter()
            .any(|other| text::is_same_foreign_key(other, key))
    };
    for key in new.foreign_keys.iter().filter(new_key) {
        let text = format!("Fails if rows refer to nothing in {}.", key.references.name);
        warnings.push(Warning::MayFail(text));
    }
    warnings
}

/// What the scratch database can't have: numbers of rows, and what belongs to
/// SQLite.
fn keep_unread(read: &mut Schema, from: &Schema) {
    for relation in &mut read.relations {
        let before = from.relations.iter().find(|other| {
            other.name == relation.name
                || other.source.is_some()
                    && other.columns.len() == relation.columns.len()
                    && other.name.eq_ignore_ascii_case(&relation.name)
        });
        relation.estimated_rows = before.and_then(|before| before.estimated_rows);
    }
}
