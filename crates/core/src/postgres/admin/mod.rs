//! Administrating PostgreSQL, from version 15 on.

mod activity;
mod explain;
mod maintenance;
mod metrics;
mod roles;
mod search;
mod statements;
mod terms;
mod tips;

use async_trait::async_trait;

use super::dialect::PostgresDialect;
use crate::{
    Dialect as _, QueryError, ServerInfo, Session,
    admin::{
        Activity, Administration, ExplainOptions, GrantChange, GrantKind, GrantObject, Grantee,
        Grants, IndexHealth, IndexReport, MaintenanceTarget, MaintenanceTask, Overview,
        PasswordChange, Plan, PlanFacts, Progress, RoleDetails, Roles, Sample, Scope, SearchTable,
        ServerSession, Statements, StatementsQuery, TableHealth, TableSearch, Terms, Tie, Tip,
        ValueSearch,
    },
};

pub struct PostgresAdministration;

/// Watching must not add to the trouble: an answer that takes this long is of
/// no use, and waiting for a lock would only make the queue longer.
const PREPARE: &str = "set statement_timeout = '30s'; set lock_timeout = '2s'; \
     set idle_in_transaction_session_timeout = '60s'";

fn literal(text: &str) -> String {
    PostgresDialect.quote_literal(text)
}

fn identifier(name: &str) -> String {
    PostgresDialect.quote_identifier(name)
}

fn qualified(schema: &str, name: &str) -> String {
    PostgresDialect.qualified_name(schema, name)
}

/// Reads a list of texts that the server wrote as JSON.
fn json_list(text: Option<&str>) -> Vec<String> {
    text.and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default()
}

#[async_trait]
impl Administration for PostgresAdministration {
    async fn prepare(&self, session: &Session) -> Result<(), QueryError> {
        session.fetch(PREPARE).await.map(drop)
    }

    fn terms(&self, _: &ServerInfo) -> Terms {
        terms::TERMS
    }

    async fn activity(&self, session: &Session) -> Result<Activity, QueryError> {
        activity::read(session).await
    }

    fn cancel_statement(&self, target: &ServerSession) -> Option<String> {
        activity::signal("pg_cancel_backend", target)
    }

    fn end_session(&self, target: &ServerSession) -> Option<String> {
        activity::signal("pg_terminate_backend", target)
    }

    async fn sample(&self, session: &Session, scope: Scope) -> Result<Sample, QueryError> {
        metrics::sample(session, scope).await
    }

    async fn overview(&self, session: &Session) -> Result<Overview, QueryError> {
        metrics::overview(session).await
    }

    async fn statements(
        &self,
        session: &Session,
        query: &StatementsQuery,
    ) -> Result<Statements, QueryError> {
        statements::read(session, query).await
    }

    fn reset_statements(&self, schema: &str) -> Option<String> {
        Some(format!(
            "select {}.pg_stat_statements_reset()",
            identifier(schema)
        ))
    }

    fn explain(
        &self,
        server: &ServerInfo,
        statement: &str,
        options: ExplainOptions,
    ) -> Result<String, QueryError> {
        explain::statement(server.major, statement, options)
    }

    fn read_plan(&self, text: &str) -> Result<Plan, QueryError> {
        explain::read(text)
    }

    async fn plan_facts(
        &self,
        session: &Session,
        _: &str,
        plan: &Plan,
    ) -> Result<PlanFacts, QueryError> {
        maintenance::plan_facts(session, plan).await
    }

    fn plan_tips(&self, plan: &Plan, facts: &PlanFacts) -> Vec<Tip> {
        tips::tips(plan, facts)
    }

    async fn table_health(&self, session: &Session) -> Result<Vec<TableHealth>, QueryError> {
        maintenance::tables(session).await
    }

    async fn index_health(&self, session: &Session) -> Result<IndexReport, QueryError> {
        maintenance::indexes(session).await
    }

    fn maintenance(
        &self,
        _: &ServerInfo,
        task: &MaintenanceTask,
        target: Option<&MaintenanceTarget>,
    ) -> Option<String> {
        maintenance::statement(task, target)
    }

    fn drop_index(&self, index: &IndexHealth) -> Option<String> {
        let name = qualified(&index.name.schema, &index.name.name);
        Some(format!("drop index concurrently {name}"))
    }

    async fn session_id(&self, session: &Session) -> Result<i64, QueryError> {
        let rows = session.fetch("select pg_catalog.pg_backend_pid()").await?;
        let id = rows.iter().next().and_then(|row| row.parse(0));
        id.ok_or_else(|| QueryError::new("The server didn't say which session this is."))
    }

    async fn progress(&self, session: &Session, of: i64) -> Result<Option<Progress>, QueryError> {
        maintenance::progress(session, of).await
    }

    async fn roles(&self, session: &Session) -> Result<Roles, QueryError> {
        roles::read(session).await
    }

    async fn grants(&self, session: &Session, grantee: &Grantee) -> Result<Grants, QueryError> {
        roles::grants(session, grantee).await
    }

    async fn grantable(
        &self,
        session: &Session,
        kind: GrantKind,
    ) -> Result<Vec<GrantObject>, QueryError> {
        roles::grantable(session, kind).await
    }

    fn privileges(&self, server: &ServerInfo, kind: GrantKind) -> &'static [&'static str] {
        roles::privileges(server.major, kind)
    }

    fn has_membership_options(&self, server: &ServerInfo) -> bool {
        server.major >= 16
    }

    fn change_role(
        &self,
        server: &ServerInfo,
        before: Option<&RoleDetails>,
        after: &RoleDetails,
        password: &PasswordChange,
    ) -> Vec<String> {
        roles::change(server.major, before, after, password)
    }

    fn drop_role(&self, name: &str, heir: Option<&str>) -> Vec<String> {
        roles::drop_role(name, heir)
    }

    async fn role_ties(&self, session: &Session, name: &str) -> Result<Vec<Tie>, QueryError> {
        roles::ties(session, name).await
    }

    fn change_grants(&self, grantee: &Grantee, changes: &[GrantChange]) -> Vec<String> {
        roles::change_grants(grantee, changes)
    }

    async fn searchable(
        &self,
        session: &Session,
        schemas: &[String],
    ) -> Result<Vec<SearchTable>, QueryError> {
        search::tables(session, schemas).await
    }

    fn search_settings(&self, _: &ServerInfo, search: &ValueSearch) -> Vec<String> {
        search::settings(search)
    }

    fn search_table(&self, search: &ValueSearch, table: &SearchTable) -> Option<TableSearch> {
        search::query(search, table)
    }
}
