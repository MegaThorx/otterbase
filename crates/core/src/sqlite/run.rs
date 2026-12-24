use std::sync::{Arc, atomic::Ordering};

use async_trait::async_trait;
use tokio::sync::oneshot;

use super::{
    error::CANCELLED,
    pipe::{Piece, pipe},
    worker::{Job, Worker},
};
use crate::{
    Capabilities, ConnectError, ConnectionParams, DriverConnection, Outcome, QueryError,
    ServerInfo,
    session::{Output, Status, Step},
};

pub(super) struct SqliteConnection {
    worker: Worker,
    server: ServerInfo,
    status: Arc<Status>,
}

pub(super) async fn connect(params: &ConnectionParams) -> Result<SqliteConnection, ConnectError> {
    let status = Arc::<Status>::default();
    let worker = Worker::start(params.clone(), status.clone()).await?;
    Ok(SqliteConnection {
        server: ServerInfo {
            version: rusqlite::version().to_owned(),
            major: 3,
            capabilities: CAPABILITIES,
            encryption: None,
            is_protected: worker.is_protected,
            exact_table_names: false,
            full_grouping: false,
        },
        worker,
        status,
    })
}

const CAPABILITIES: Capabilities = Capabilities {
    schemas_are_databases: false,
    schemas: true,
    read_only_sessions: true,
    transactions: true,
    transactional_ddl: true,
    explain: true,
    measured_plans: false,
    materialized_views: false,
    partitions: false,
    functions: false,
    procedures: false,
    triggers: true,
    sequences: false,
    enums: false,
    domains: false,
    extensions: false,
    row_policies: false,
    roles: false,
    copy: false,
    sessions: false,
    monitoring: false,
    statement_statistics: false,
    maintenance: true,
    settings: true,
    value_search: true,
};

impl Drop for SqliteConnection {
    /// The thread ends once it has nothing to do any more.
    fn drop(&mut self) {
        self.worker.shared.stop.store(true, Ordering::Release);
        self.worker.interrupt.interrupt();
    }
}

fn closed() -> QueryError {
    QueryError::new("The connection was closed.")
}

/// Whether SQLite would already act on the statement when it only reads it.
fn acts_early(statement: &str) -> bool {
    use crate::dialect::{TokenKind, tokens};
    tokens(statement, &super::dialect::RULES)
        .filter(|token| token.kind == TokenKind::Word)
        .take(4)
        .any(|token| statement[token.range].eq_ignore_ascii_case("pragma"))
}

#[async_trait]
impl DriverConnection for SqliteConnection {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn status(&self) -> Arc<Status> {
        self.status.clone()
    }

    async fn run(&mut self, statement: &str, output: &mut Output) -> Result<Outcome, QueryError> {
        self.worker.shared.stop.store(false, Ordering::Release);
        let (pipe, mut pieces) = pipe();
        let job = Job::Run(statement.to_owned(), pipe);
        self.worker.jobs.send(job).map_err(|_| closed())?;
        let mut passed = 0;
        loop {
            if output.is_skipping() {
                pieces.closer().close();
            }
            match output.next(&mut pieces).await {
                Step::Cancel => {
                    self.worker.shared.stop.store(true, Ordering::Release);
                    pieces.closer().close();
                    self.worker.interrupt.interrupt();
                }
                Step::Message(Some(Piece::Columns(columns))) => output.start_result(columns).await,
                Step::Message(Some(Piece::Rows(batch))) => {
                    for row in 0..batch.rows() {
                        let cells = || {
                            (0..batch.columns()).map(|column| {
                                let text = batch.cell(row, column)?;
                                Some((text, batch.storage(row, column)?))
                            })
                        };
                        output.stored_row(cells).await;
                        if output.is_skipping() {
                            break;
                        }
                        passed += 1;
                    }
                    pieces.taken();
                }
                Step::Message(Some(Piece::Done(result))) => {
                    let ended = result?;
                    let is_cut = ended.reads && (ended.left || passed < ended.rows);
                    if is_cut && output.is_cancelled() {
                        return Err(QueryError::new(CANCELLED));
                    }
                    let rows = if is_cut { passed } else { ended.rows };
                    return Ok(Outcome { rows, tag: None });
                }
                Step::Message(None) => return Err(closed()),
            }
        }
    }

    async fn examine(&mut self, statement: &str) -> Option<Result<(), QueryError>> {
        if acts_early(statement) {
            return Some(Ok(()));
        }
        let (answer, result) = oneshot::channel();
        let job = Job::Examine(statement.to_owned(), answer);
        self.worker.jobs.send(job).ok()?;
        result.await.ok()
    }
}
