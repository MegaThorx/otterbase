//! Looking after a server: who is on it, what it is busy with, who may do
//! what, and how its tables are doing.
//!
//! A driver that can do any of this implements [`Administration`] and returns
//! it from [`Driver::administration`](crate::Driver::administration). What a
//! server supports is in its [`Capabilities`](crate::Capabilities); a method
//! that isn't supported returns an error. The models here, and everything
//! computed from them, are the same for every database.

mod activity;
pub(crate) mod advice;
mod maintenance;
mod metrics;
mod plan;
mod roles;
mod search;
mod settings;
mod statements;
mod terms;

use async_trait::async_trait;

use crate::{QueryError, Rows, ServerInfo, Session};

pub use activity::*;
pub use maintenance::*;
pub use metrics::*;
pub use plan::*;
pub use roles::*;
pub use search::*;
pub use settings::*;
pub use statements::*;
pub use terms::*;

fn unsupported<T>() -> Result<T, QueryError> {
    Err(QueryError::new("This server doesn't support that."))
}

/// What a driver knows about administrating its servers. Methods that return
/// SQL don't run it: the caller asks the user first.
#[async_trait]
pub trait Administration: Send + Sync {
    /// Limits how long the queries of this trait may take, so that watching a
    /// busy server doesn't make things worse. For a session of one's own.
    async fn prepare(&self, _session: &Session) -> Result<(), QueryError> {
        Ok(())
    }

    /// How the interface speaks about this server.
    fn terms(&self, _server: &ServerInfo) -> Terms {
        Terms::default()
    }

    // --- Sessions and locks ---

    /// Everyone connected, and who waits for whom.
    async fn activity(&self, _session: &Session) -> Result<Activity, QueryError> {
        unsupported()
    }

    /// Stops the running statement of a session. [`Self::signalled`] reads
    /// what the server says to that.
    fn cancel_statement(&self, _target: &ServerSession) -> Option<String> {
        None
    }

    /// Ends a session. Its answer is read as above.
    fn end_session(&self, _target: &ServerSession) -> Option<String> {
        None
    }

    /// Whether [`Self::cancel_statement`] or [`Self::end_session`] worked, or
    /// `None` if the session was gone.
    fn signalled(&self, answer: Result<Rows, QueryError>) -> Result<Option<bool>, QueryError> {
        Ok(answer?.iter().next().map(|row| row.bool(0)))
    }

    // --- Dashboard ---

    /// Counters and gauges, cheap enough to read every other second.
    async fn sample(&self, _session: &Session, _scope: Scope) -> Result<Sample, QueryError> {
        unsupported()
    }

    /// What changes slowly and costs more to read.
    async fn overview(&self, _session: &Session) -> Result<Overview, QueryError> {
        unsupported()
    }

    // --- Statements ---

    async fn statements(
        &self,
        _session: &Session,
        _query: &StatementsQuery,
    ) -> Result<Statements, QueryError> {
        unsupported()
    }

    /// Forgets the statistics about statements.
    fn reset_statements(&self, _schema: &str) -> Option<String> {
        None
    }

    /// The statement after which names belong to this database, for servers
    /// where a session can change that.
    fn enter_database(&self, _name: &str) -> Option<String> {
        None
    }

    // --- Plans ---

    /// The statement that asks for the plan of another one.
    fn explain(
        &self,
        _server: &ServerInfo,
        _statement: &str,
        _options: ExplainOptions,
    ) -> Result<String, QueryError> {
        unsupported()
    }

    /// Statements to run before and after the one of [`Self::explain`], for
    /// servers where a setting decides about the form of the answer.
    fn explain_settings(&self, _server: &ServerInfo, _explain: &str) -> Option<[&'static str; 2]> {
        None
    }

    /// What it means to measure a statement that isn't only a query. Fails if
    /// that is impossible.
    async fn measuring(
        &self,
        _session: &Session,
        _statement: &str,
    ) -> Result<Measuring, QueryError> {
        Ok(Measuring::default())
    }

    /// Reads what [`Self::explain`] returned.
    fn read_plan(&self, _text: &str) -> Result<Plan, QueryError> {
        unsupported()
    }

    /// What the tips need to know about the tables of a plan.
    async fn plan_facts(
        &self,
        _session: &Session,
        _statement: &str,
        _plan: &Plan,
    ) -> Result<PlanFacts, QueryError> {
        Ok(PlanFacts::default())
    }

    fn plan_tips(&self, _plan: &Plan, _facts: &PlanFacts) -> Vec<Tip> {
        Vec::new()
    }

    // --- Maintenance ---

    async fn table_health(&self, _session: &Session) -> Result<Vec<TableHealth>, QueryError> {
        unsupported()
    }

    async fn index_health(&self, _session: &Session) -> Result<IndexReport, QueryError> {
        unsupported()
    }

    /// The statement for one target, or for the whole database without one.
    fn maintenance(
        &self,
        _server: &ServerInfo,
        _task: &MaintenanceTask,
        _target: Option<&MaintenanceTarget>,
    ) -> Option<String> {
        None
    }

    /// The statement that removes an index, without blocking others if that
    /// is possible.
    fn drop_index(&self, _index: &IndexHealth) -> Option<String> {
        None
    }

    /// What others can't do meanwhile. `None` if they hardly notice.
    fn maintenance_blocks(&self, task: &MaintenanceTask) -> Option<&'static str> {
        task.blocks()
    }

    /// What a maintenance statement returned, for servers that don't fail or
    /// give notices but list what happened.
    fn maintenance_report(&self, _rows: &Rows) -> MaintenanceReport {
        MaintenanceReport::default()
    }

    /// How a database is set up, with what can be changed about it.
    async fn settings(&self, _session: &Session) -> Result<Vec<DatabaseSetting>, QueryError> {
        unsupported()
    }

    /// The number of this session, by which others find its progress.
    async fn session_id(&self, _session: &Session) -> Result<i64, QueryError> {
        unsupported()
    }

    /// How far another session is with its maintenance. `None` if the server
    /// doesn't tell.
    async fn progress(&self, _session: &Session, _of: i64) -> Result<Option<Progress>, QueryError> {
        Ok(None)
    }

    // --- Roles ---

    async fn roles(&self, _session: &Session) -> Result<Roles, QueryError> {
        unsupported()
    }

    /// What was granted to one role, or to everyone.
    async fn grants(&self, _session: &Session, _grantee: &Grantee) -> Result<Grants, QueryError> {
        unsupported()
    }

    /// Objects of a kind that something can be granted on.
    async fn grantable(
        &self,
        _session: &Session,
        _kind: GrantKind,
    ) -> Result<Vec<GrantObject>, QueryError> {
        unsupported()
    }

    /// Every privilege there is for a kind of object.
    fn privileges(&self, _server: &ServerInfo, _kind: GrantKind) -> &'static [&'static str] {
        &[]
    }

    /// The full name that a role will have.
    fn role_name(
        &self,
        _server: &ServerInfo,
        _before: Option<&RoleDetails>,
        after: &RoleDetails,
    ) -> String {
        after.name.clone()
    }

    /// The statements that turn `before` into `after`. Without `before` the
    /// role is created. A password in them is hashed.
    fn change_role(
        &self,
        _server: &ServerInfo,
        _before: Option<&RoleDetails>,
        _after: &RoleDetails,
        _password: &PasswordChange,
    ) -> Vec<String> {
        Vec::new()
    }

    /// The statements that remove a role. What it owns in this database goes
    /// to `heir`, if there is one.
    fn drop_role(&self, _name: &str, _heir: Option<&str>) -> Vec<String> {
        Vec::new()
    }

    /// What a role owns, or was granted, by database.
    async fn role_ties(&self, _session: &Session, _name: &str) -> Result<Vec<Tie>, QueryError> {
        unsupported()
    }

    fn change_grants(&self, _grantee: &Grantee, _changes: &[GrantChange]) -> Vec<String> {
        Vec::new()
    }

    // --- Searching values ---

    /// Tables with their columns, for [`Self::search_table`]. Without schemas,
    /// those of all that aren't the server's own.
    async fn searchable(
        &self,
        _session: &Session,
        _schemas: &[String],
    ) -> Result<Vec<SearchTable>, QueryError> {
        unsupported()
    }

    /// Statements that make a session read-only and limit how long each
    /// search may take.
    fn search_settings(&self, _server: &ServerInfo, _search: &ValueSearch) -> Vec<String> {
        Vec::new()
    }

    /// The query for one table. `None` if none of its columns can hold the
    /// value. See [`TableSearch`].
    fn search_table(&self, _search: &ValueSearch, _table: &SearchTable) -> Option<TableSearch> {
        None
    }
}
