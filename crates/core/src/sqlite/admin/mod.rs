//! Looking after a database file. There is no server, so there are no
//! sessions, roles, or counters.

mod health;
mod plan;
mod search;
mod settings;

use async_trait::async_trait;

use super::dialect::SqliteDialect;
use crate::{
    Dialect as _, QueryError, Rows, ServerInfo, Session,
    admin::{
        Administration, DatabaseSetting, ExplainOptions, IndexHealth, IndexReport,
        MaintenanceReport, MaintenanceTarget, MaintenanceTask, Plan, PlanFacts, SearchTable,
        TableHealth, TableSearch, Terms, Tip, ValueSearch,
    },
    catalog::ObjectName,
};

pub struct SqliteAdministration;

fn quoted(name: &str) -> String {
    SqliteDialect.quote_identifier(name)
}

fn qualified(name: &ObjectName) -> String {
    SqliteDialect.qualified_name(&name.schema, &name.name)
}

#[async_trait]
impl Administration for SqliteAdministration {
    fn terms(&self, _: &ServerInfo) -> Terms {
        Terms {
            tables_note: "Sizes and rows are counted, not estimated.",
            indexes_note: "SQLite doesn't count how often an index is used.",
            ..Terms::default()
        }
    }

    fn explain(
        &self,
        _: &ServerInfo,
        statement: &str,
        options: ExplainOptions,
    ) -> Result<String, QueryError> {
        plan::statement(statement, options)
    }

    fn read_plan(&self, text: &str) -> Result<Plan, QueryError> {
        plan::read(text)
    }

    async fn plan_facts(
        &self,
        session: &Session,
        statement: &str,
        plan: &Plan,
    ) -> Result<PlanFacts, QueryError> {
        plan::facts(session, statement, plan).await
    }

    fn plan_tips(&self, plan: &Plan, facts: &PlanFacts) -> Vec<Tip> {
        plan::tips(plan, facts)
    }

    async fn table_health(&self, session: &Session) -> Result<Vec<TableHealth>, QueryError> {
        health::tables(session).await
    }

    async fn index_health(&self, session: &Session) -> Result<IndexReport, QueryError> {
        health::indexes(session).await
    }

    fn maintenance(
        &self,
        _: &ServerInfo,
        task: &MaintenanceTask,
        target: Option<&MaintenanceTarget>,
    ) -> Option<String> {
        health::statement(task, target)
    }

    fn maintenance_blocks(&self, task: &MaintenanceTask) -> Option<&'static str> {
        health::blocks(task)
    }

    fn drop_index(&self, index: &IndexHealth) -> Option<String> {
        (!index.is_needed).then(|| format!("drop index {}", qualified(&index.name)))
    }

    fn maintenance_report(&self, rows: &Rows) -> MaintenanceReport {
        health::report(rows)
    }

    /// Nobody else could look it up.
    async fn session_id(&self, _: &Session) -> Result<i64, QueryError> {
        Ok(0)
    }

    async fn settings(&self, session: &Session) -> Result<Vec<DatabaseSetting>, QueryError> {
        settings::read(session).await
    }

    async fn searchable(
        &self,
        session: &Session,
        schemas: &[String],
    ) -> Result<Vec<SearchTable>, QueryError> {
        search::tables(session, schemas).await
    }

    fn search_settings(&self, _: &ServerInfo, _: &ValueSearch) -> Vec<String> {
        vec!["pragma query_only = on".to_owned()]
    }

    fn search_table(&self, search: &ValueSearch, table: &SearchTable) -> Option<TableSearch> {
        search::query(search, table)
    }
}

fn literal(text: &str) -> String {
    SqliteDialect.quote_literal(text)
}
