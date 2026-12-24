//! Runs a script in a database in memory. Nothing in it can reach a file.

use rusqlite::{
    Connection,
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
};

use crate::{
    QueryError,
    catalog::Schema,
    compare::Workbench,
    dialect::{TokenKind, tokens},
    sqlite::{dialect::RULES, dialect::unquoted, error::query_error, introspect, open},
    transfer::Control,
};

/// More is no script that defines something: `create table … as select` can go
/// on for ever.
const MAX_PAGES: u32 = 1 << 18;

pub struct SqliteWorkbench;

impl Workbench for SqliteWorkbench {
    fn define(
        &self,
        statements: &[String],
        control: &Control,
    ) -> Result<Schema, (usize, QueryError)> {
        let db = open_alone(control).map_err(|error| (0, query_error(error)))?;
        for (ix, sql) in statements.iter().enumerate() {
            let done = db.execute_batch(sql);
            done.map_err(|error| (ix, query_error(error)))?;
        }
        introspect::read_from(&db, "main")
            .ok_or_else(|| (0, QueryError::new("What the script made can't be read.")))
    }

    /// `sqlite3` dumps a virtual table by writing into the list of all tables.
    fn hidden(&self, sql: &str) -> Option<String> {
        let found: Vec<_> = tokens(sql, &RULES)
            .filter(|token| token.kind != TokenKind::Comment)
            .collect();
        let text = |ix: usize| found.get(ix).map_or("", |token| &sql[token.range.clone()]);
        let is_list = ["sqlite_schema", "sqlite_master"]
            .iter()
            .any(|name| unquoted(text(2)).eq_ignore_ascii_case(name));
        if !text(0).eq_ignore_ascii_case("insert") || !is_list {
            return None;
        }
        let strings = found.iter().rev();
        let last = strings
            .map(|token| &sql[token.range.clone()])
            .find(|text| text.starts_with('\''))?;
        let definition = last.get(1..last.len() - 1)?.replace("''", "'");
        let is_virtual = definition
            .get(..15)
            .is_some_and(|start| start.eq_ignore_ascii_case("create virtual "));
        is_virtual.then_some(definition)
    }
}

fn open_alone(control: &Control) -> Result<Connection, rusqlite::Error> {
    let mut db = open::scratch()?;
    db.pragma_update(None, "max_page_count", MAX_PAGES)?;
    db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    db.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        _ => Authorization::Allow,
    }))?;
    let control = control.clone();
    db.progress_handler(10_000, Some(move || control.is_cancelled()))?;
    Ok(db)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::transfer::{JobError, Running};

    fn define(statements: &[&str]) -> Result<Schema, (usize, QueryError)> {
        let statements: Vec<_> = statements.iter().map(|sql| (*sql).to_owned()).collect();
        let result = Arc::new(Mutex::new(None));
        let place = result.clone();
        let running = Running::start(move |control| {
            *place.lock().unwrap() = Some(SqliteWorkbench.define(&statements, control));
            Ok::<_, JobError>(())
        });
        running.result_blocking().unwrap();
        let result = result.lock().unwrap().take();
        result.unwrap()
    }

    #[test]
    fn nothing_gets_out() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.db").display().to_string();
        for sql in [
            format!("attach '{file}' as a"),
            format!("vacuum into '{file}'"),
            format!("create table a as select load_extension('{file}')"),
        ] {
            assert!(define(&[&sql]).is_err(), "{sql}");
        }
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
        let endless = "create table a as with recursive n (i) as \
                       (select 1 union all select 2 from n) select randomblob(100000) x from n";
        assert!(define(&[endless]).is_err());
    }

    #[test]
    fn virtual_tables_are_found_in_dumps() {
        let find = |sql| SqliteWorkbench.hidden(sql);
        let sql = "INSERT INTO sqlite_schema(type,name,tbl_name,rootpage,sql) VALUES('table','f',\
                   'f',0,'CREATE VIRTUAL TABLE f USING fts5(a, tokenize = ''porter'')')";
        assert_eq!(
            find(sql).unwrap(),
            "CREATE VIRTUAL TABLE f USING fts5(a, tokenize = 'porter')"
        );
        assert_eq!(
            find("insert into a values ('create virtual table b')"),
            None
        );
        assert_eq!(
            find("insert into sqlite_schema values ('drop table a')"),
            None
        );
    }
}
