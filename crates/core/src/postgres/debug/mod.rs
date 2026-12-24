//! Debugging PL/pgSQL with the `pldbgapi` extension.
//!
//! Two sessions take part. The target runs the call, and the server makes it
//! wait at each breakpoint. The proxy tells it what to do next. See "The
//! debugger" in docs/ARCHITECTURE.md for what the extension needs to be
//! treated with care for.

mod actor;
mod proxy;
mod scan;
mod track;

use async_trait::async_trait;

pub(super) use actor::NOTHING;

use super::dialect::PostgresDialect;
use crate::{
    Connection, Dialect as _, QueryError, Session,
    catalog::{Routine, RoutineKind},
    debug::{Debugger, Debugging, Plan, Readiness, Source, controls},
};

pub struct PgDebugger;

/// The library that has to be loaded when the server starts.
const LIBRARY: &str = "plugin_debugger";

/// From this version on, a session notices that its client is gone while it
/// waits, which a crash of the app has to count on.
const OLDEST: u32 = 14;

fn literal(text: &str) -> String {
    PostgresDialect.quote_literal(text)
}

#[async_trait]
impl Debugger for PgDebugger {
    fn can_debug(&self, routine: &Routine) -> bool {
        routine.language.eq_ignore_ascii_case("plpgsql")
            && matches!(routine.kind, RoutineKind::Function | RoutineKind::Procedure)
    }

    async fn readiness(&self, session: &Session) -> Result<Readiness, QueryError> {
        let rows = session
            .fetch(
                "select exists (select from pg_available_extensions where name = 'pldbgapi'), \
                 exists (select from pg_extension where extname = 'pldbgapi'), \
                 (select setting from pg_settings where name = 'shared_preload_libraries'), \
                 (select rolsuper from pg_roles where rolname = current_user), \
                 current_user, current_database()",
            )
            .await?;
        let row = rows
            .iter()
            .next()
            .ok_or_else(|| QueryError::new("The server gave no answer."))?;
        let loaded = row.get(2);
        Ok(Readiness {
            needs_version: (session.server().major < OLDEST).then_some(OLDEST),
            available: row.bool(0),
            installed: row.bool(1),
            preloaded: loaded.map(is_loaded),
            allowed: row.bool(3),
            user: row.text(4).to_owned(),
            database: row.text(5).to_owned(),
            install: "CREATE EXTENSION pldbgapi".to_owned(),
            setting: setting(loaded.unwrap_or_default()),
        })
    }

    async fn source(&self, session: &Session, id: u32) -> Result<Option<Source>, QueryError> {
        Ok(read(session, id).await?.map(|code| code.source))
    }

    fn start(&self, connection: &Connection, plan: Plan) -> Debugging {
        let (debugging, controls) = controls();
        let (_, _, handle) = connection.way();
        handle.spawn(actor::run(connection.clone(), plan, controls));
        debugging
    }
}

fn libraries(setting: &str) -> impl Iterator<Item = &str> {
    let names = setting.split(',');
    names
        .map(|name| name.trim().trim_matches('"'))
        .filter(|name| !name.is_empty())
}

fn is_loaded(setting: &str) -> bool {
    libraries(setting).any(|name| name.rsplit('/').next() == Some(LIBRARY))
}

/// The line for `postgresql.conf` that keeps what is loaded already.
fn setting(loaded: &str) -> String {
    let mut all: Vec<&str> = libraries(loaded).collect();
    if !is_loaded(loaded) {
        all.push(LIBRARY);
    }
    format!("shared_preload_libraries = {}", literal(&all.join(",")))
}

/// A routine as the debugger needs to know it.
#[derive(Debug, Clone, Default)]
struct Code {
    source: Source,
    /// The breakpoint that every call passes first, if there is one.
    entry: Option<usize>,
    arguments: Vec<String>,
    declared: Vec<String>,
}

async fn read(session: &Session, id: u32) -> Result<Option<Code>, QueryError> {
    let rows = session
        .fetch(&format!(
            "select format('%I.%I(%s)', n.nspname, p.proname, \
             pg_get_function_identity_arguments(p.oid)), p.prosrc, \
             p.prorettype = 'pg_catalog.trigger'::regtype, \
             array_to_json(p.proargnames) \
             from pg_proc p join pg_namespace n on n.oid = p.pronamespace where p.oid = {id}"
        ))
        .await?;
    let Some(row) = rows.iter().next() else {
        return Ok(None);
    };
    let scan = scan::scan(row.text(1));
    let arguments: Option<Vec<Option<String>>> = row
        .get(3)
        .and_then(|names| serde_json::from_str(names).ok());
    Ok(Some(Code {
        entry: scan
            .first
            .filter(|first| !first.is_nested)
            .map(|first| first.line),
        source: Source {
            id,
            name: row.text(0).to_owned(),
            text: row.text(1).to_owned(),
            lines: scan.lines,
            first: scan.first.map(|first| first.line),
            is_trigger: row.bool(2),
        },
        arguments: arguments
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .filter(|name| !name.is_empty())
            .collect(),
        declared: scan.declared,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_is_loaded() {
        assert_eq!(setting(""), "shared_preload_libraries = 'plugin_debugger'");
        assert_eq!(
            setting("pg_stat_statements, auto_explain"),
            "shared_preload_libraries = 'pg_stat_statements,auto_explain,plugin_debugger'"
        );
        assert!(is_loaded("a, $libdir/plugin_debugger"));
        assert!(!is_loaded("plugin_debugger_2"));
    }
}
