//! Administrating MySQL from version 8 on, and MariaDB from 10.6 on. Both
//! grew from the same program, and what they tell about themselves differs a
//! little everywhere.

mod activity;
mod explain;
mod maintenance;
mod metrics;
mod plan_blocks;
mod plan_tree;
mod roles;
mod search;
mod statements;
mod terms;
mod tips;

use async_trait::async_trait;

use super::{dialect::MySqlDialect, introspect::Version};
use crate::{
    Dialect as _, QueryError, Rows, ServerInfo, Session,
    admin::{
        Activity, Administration, ExplainOptions, GrantChange, GrantKind, GrantObject, Grantee,
        Grants, IndexHealth, IndexReport, MaintenanceReport, MaintenanceTarget, MaintenanceTask,
        Measuring, Overview, PasswordChange, Plan, PlanFacts, RoleDetails, Roles, Sample, Scope,
        SearchTable, ServerSession, Statements, StatementsQuery, TableHealth, TableSearch, Terms,
        Tie, Tip, ValueSearch,
    },
};

pub struct MySqlAdministration;

fn literal(text: &str) -> String {
    MySqlDialect.quote_literal(text)
}

fn identifier(name: &str) -> String {
    MySqlDialect.quote_identifier(name)
}

fn qualified(schema: &str, name: &str) -> String {
    MySqlDialect.qualified_name(schema, name)
}

fn is_maria(server: &ServerInfo) -> bool {
    Version::of(server).is_maria
}

/// The server knows, but this user may not.
fn is_denied(error: &QueryError) -> bool {
    matches!(
        error.code.as_deref(),
        Some("1044" | "1045" | "1142" | "1143" | "1227" | "1370")
    )
}

/// What not everybody may read, or `None` for those who may not.
async fn if_allowed(session: &Session, sql: &str) -> Result<Option<Rows>, QueryError> {
    match session.fetch(sql).await {
        Ok(rows) => Ok(Some(rows)),
        Err(error) if is_denied(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// While it is there, the server measures tables instead of telling what it
/// knew a day ago, which MySQL does.
struct FreshSizes(bool);

async fn fresh_sizes(session: &Session) -> Result<FreshSizes, QueryError> {
    let has_cache = !is_maria(session.server());
    if has_cache {
        let sql = "set information_schema_stats_expiry = 0";
        session.fetch(sql).await?;
    }
    Ok(FreshSizes(has_cache))
}

impl FreshSizes {
    async fn end(self, session: &Session) -> Result<(), QueryError> {
        if self.0 {
            let sql = "set information_schema_stats_expiry = default";
            session.fetch(sql).await?;
        }
        Ok(())
    }
}

/// The only number of a result.
async fn number(session: &Session, sql: &str) -> Result<f64, QueryError> {
    let rows = session.fetch(sql).await?;
    let row = rows.iter().next();
    Ok(row.and_then(|row| row.parse(0)).unwrap_or_default())
}

#[async_trait]
impl Administration for MySqlAdministration {
    /// Watching must not add to the trouble: an answer that takes this long is
    /// of no use, and waiting for a lock would only make the queue longer.
    async fn prepare(&self, session: &Session) -> Result<(), QueryError> {
        let limit = match is_maria(session.server()) {
            true => "max_statement_time = 30",
            false => "max_execution_time = 30000",
        };
        let sql = format!(
            "set session {limit}, session lock_wait_timeout = 2, \
             session innodb_lock_wait_timeout = 2"
        );
        session.fetch(&sql).await.map(drop)
    }

    fn terms(&self, server: &ServerInfo) -> Terms {
        match is_maria(server) {
            true => terms::mariadb(Version::of(server)),
            false => terms::MYSQL,
        }
    }

    async fn activity(&self, session: &Session) -> Result<Activity, QueryError> {
        activity::read(session).await
    }

    fn cancel_statement(&self, target: &ServerSession) -> Option<String> {
        Some(format!("kill query {}", target.id))
    }

    fn end_session(&self, target: &ServerSession) -> Option<String> {
        Some(format!("kill {}", target.id))
    }

    fn signalled(&self, answer: Result<Rows, QueryError>) -> Result<Option<bool>, QueryError> {
        activity::signalled(answer)
    }

    async fn sample(&self, session: &Session, _: Scope) -> Result<Sample, QueryError> {
        metrics::sample(session).await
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

    fn reset_statements(&self, _: &str) -> Option<String> {
        Some(format!("truncate table {}", statements::DIGESTS))
    }

    fn enter_database(&self, name: &str) -> Option<String> {
        Some(format!("use {}", identifier(name)))
    }

    fn explain(
        &self,
        server: &ServerInfo,
        statement: &str,
        options: ExplainOptions,
    ) -> Result<String, QueryError> {
        explain::statement(server, statement, options)
    }

    fn explain_settings(&self, server: &ServerInfo, explain: &str) -> Option<[&'static str; 2]> {
        explain::settings(server, explain)
    }

    async fn measuring(&self, session: &Session, sql: &str) -> Result<Measuring, QueryError> {
        explain::measuring(session, sql).await
    }

    fn read_plan(&self, text: &str) -> Result<Plan, QueryError> {
        explain::read(text)
    }

    async fn plan_facts(
        &self,
        session: &Session,
        statement: &str,
        plan: &Plan,
    ) -> Result<PlanFacts, QueryError> {
        explain::facts(session, statement, plan).await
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
        maintenance::statement(task, target?)
    }

    fn maintenance_report(&self, rows: &Rows) -> MaintenanceReport {
        maintenance::report(rows)
    }

    fn drop_index(&self, index: &IndexHealth) -> Option<String> {
        (index.name.name != "PRIMARY").then(|| {
            let table = qualified(&index.name.schema, &index.table);
            format!("drop index {} on {table}", identifier(&index.name.name))
        })
    }

    async fn session_id(&self, session: &Session) -> Result<i64, QueryError> {
        number(session, "select connection_id()")
            .await
            .map(|id| id as i64)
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
        roles::privileges(server, kind)
    }

    fn role_name(
        &self,
        server: &ServerInfo,
        before: Option<&RoleDetails>,
        after: &RoleDetails,
    ) -> String {
        roles::name_of(server, before, after)
    }

    fn change_role(
        &self,
        server: &ServerInfo,
        before: Option<&RoleDetails>,
        after: &RoleDetails,
        password: &PasswordChange,
    ) -> Vec<String> {
        roles::change(server, before, after, password)
    }

    fn drop_role(&self, name: &str, _: Option<&str>) -> Vec<String> {
        roles::drop_role(name)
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

    fn search_settings(&self, server: &ServerInfo, search: &ValueSearch) -> Vec<String> {
        search::settings(search, server)
    }

    fn search_table(&self, search: &ValueSearch, table: &SearchTable) -> Option<TableSearch> {
        search::query(search, table)
    }
}
