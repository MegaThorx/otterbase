//! A database in memory with the same tables, but without their rows. Changes
//! run here first: only SQLite itself knows how it writes a definition anew
//! when something in it gets another name.

use rusqlite::Connection;

use super::{Dialect as _, SqliteDialect, objects};
use crate::catalog::{RelationKind, Schema};

pub struct Scratch {
    db: Connection,
    name: String,
}

impl Scratch {
    /// `None` if something can't be created here, such as a virtual table of
    /// an extension that others use.
    pub fn new(schema: &Schema) -> Option<Self> {
        let db = crate::sqlite::open::scratch().ok()?;
        if schema.name != objects::MAIN {
            let name = SqliteDialect.quote_identifier(&schema.name);
            db.execute_batch(&format!("attach ':memory:' as {name}"))
                .ok()?;
        }
        let scratch = Self {
            db,
            name: schema.name.clone(),
        };
        let own = || schema.relations.iter().filter(|r| r.extension.is_none());
        for table in own().filter(|relation| relation.kind == RelationKind::Table) {
            let name = objects::name(&schema.name, &table.name);
            let sql = objects::create_relation(&name, table);
            if scratch.run(&sql).is_err() {
                table.access_method.as_ref()?;
                scratch.pretend(&table.name, &sql)?;
            }
        }
        for view in own().filter(|relation| relation.kind == RelationKind::View) {
            let name = objects::name(&schema.name, &view.name);
            scratch.run(&objects::create_relation(&name, view)).ok()?;
        }
        // New ones can refer to what isn't there yet.
        for relation in own() {
            for index in relation.indexes.iter().filter(|index| !index.constraint) {
                let _ = scratch.run(&objects::placed(&index.definition, &schema.name));
            }
            for trigger in &relation.triggers {
                let _ = scratch.run(&objects::placed(&trigger.definition, &schema.name));
            }
        }
        Some(scratch)
    }

    /// Lists a virtual table without its module.
    fn pretend(&self, name: &str, sql: &str) -> Option<()> {
        let schema = SqliteDialect.quote_identifier(&self.name);
        let (name, sql) = (
            SqliteDialect.quote_literal(name),
            SqliteDialect.quote_literal(sql),
        );
        self.run(&format!(
            "pragma writable_schema = on; \
             insert into {schema}.sqlite_schema values ('table', {name}, {name}, 0, {sql}); \
             pragma writable_schema = reset"
        ))
        .ok()
    }

    pub fn run(&self, sql: &str) -> Result<(), String> {
        self.db.execute_batch(sql).map_err(|error| match error {
            rusqlite::Error::SqliteFailure(_, Some(message)) => message,
            rusqlite::Error::SqlInputError { msg, .. } => msg,
            error => error.to_string(),
        })
    }

    pub fn read(&self) -> Option<Schema> {
        crate::sqlite::introspect::read_from(&self.db, &self.name)
    }

    /// Runs statements, and takes them back unless `keep` likes what became
    /// of the schema.
    pub fn attempt(&self, statements: &[String], keep: impl FnOnce(&Schema) -> bool) -> bool {
        if self.run("savepoint attempt").is_err() {
            return false;
        }
        let is_kept = statements.iter().all(|sql| self.run(sql).is_ok())
            && self.read().is_some_and(|schema| keep(&schema));
        if !is_kept {
            let _ = self.run("rollback to attempt");
        }
        let _ = self.run("release attempt");
        is_kept
    }

    /// What SQLite says about the first view or trigger that doesn't work.
    pub fn broken(&self) -> Option<String> {
        let schema = SqliteDialect.quote_identifier(&self.name);
        self.run("savepoint look").ok()?;
        let table = format!("{schema}.\"otterbase look\"");
        // Before it gives a table another name, it goes through all of them.
        let result = self
            .run(&format!("create table {table} (a)"))
            .and_then(|()| self.run(&format!("alter table {table} rename to \"otterbase saw\"")));
        let _ = self.run("rollback to look; release look");
        result.err()
    }
}
