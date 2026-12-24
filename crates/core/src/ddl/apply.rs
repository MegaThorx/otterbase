//! Runs a plan, and says exactly how far it got.

use std::{
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{Plan, design::same_objects};
use crate::{
    ConnectError, Connection, Query, QueryError, QueryEvent, Session, TransactionState,
    catalog::{Catalog, Introspect},
    session::{Origin, Request},
};

/// How long to try to read the objects again while somebody has them locked.
const PATIENCE: Duration = Duration::from_secs(10);
const PAUSE: Duration = Duration::from_millis(50);

/// What a plan was made for. If the server has something else by now, nothing
/// is run.
#[derive(Debug, Clone)]
pub struct Baseline {
    /// How `catalog` was read.
    pub what: Introspect,
    pub catalog: Arc<Catalog>,
}

/// Everything has run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied;

#[derive(Debug, Clone)]
pub enum ApplyError {
    /// There was no connection to run it on. Nothing has happened.
    Connect(ConnectError),
    /// Somebody else has changed something meanwhile, which now looks like
    /// this. Nothing has happened.
    Changed(Arc<Catalog>),
    Failed {
        /// This many of the first steps are final. The others have not
        /// happened, or were taken back.
        applied: usize,
        /// The step that failed. `None` if it wasn't any of them, as when the
        /// server finds something wrong at the very end of a transaction.
        step: Option<usize>,
        error: QueryError,
        /// The connection broke at a moment when the server may have finished
        /// the steps after those or not.
        uncertain: bool,
    },
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(error) => error.fmt(f),
            Self::Changed(_) => f.write_str("Somebody else has changed this meanwhile."),
            Self::Failed { error, .. } => error.fmt(f),
        }
    }
}

impl std::error::Error for ApplyError {}

#[derive(Debug, Clone)]
pub enum ApplyEvent {
    /// This step has started.
    Step(usize),
    /// The last event.
    Done(Result<Applied, ApplyError>),
}

/// A plan that is running. It runs to its end even if this is dropped.
pub struct Apply {
    events: async_channel::Receiver<ApplyEvent>,
    stop: Arc<Stop>,
}

#[derive(Default)]
struct Stop {
    /// The statement that runs, and whether nothing more should.
    state: Mutex<(Option<Arc<Query>>, bool)>,
}

impl Apply {
    pub fn events(&self) -> async_channel::Receiver<ApplyEvent> {
        self.events.clone()
    }

    /// Stops the step that is running. The steps of its transaction are taken
    /// back.
    pub fn cancel(&self) {
        if let Ok(mut state) = self.stop.state.lock() {
            state.1 = true;
            if let Some(query) = &state.0 {
                query.cancel();
            }
        }
    }

    /// Waits for the end.
    pub async fn finish(self) -> Result<Applied, ApplyError> {
        while let Ok(event) = self.events.recv().await {
            if let ApplyEvent::Done(result) = event {
                return result;
            }
        }
        Err(ApplyError::Failed {
            applied: 0,
            step: None,
            error: QueryError::new("The connection was closed."),
            uncertain: true,
        })
    }
}

/// Runs a plan on a session of its own.
///
/// Steps share a transaction as far as the server allows it. Within the first
/// one, the objects are read again, so that nobody can change them between
/// that and the plan.
pub fn apply(connection: &Connection, plan: Plan, baseline: Option<Baseline>) -> Apply {
    let (tx, events) = async_channel::unbounded();
    let stop = Arc::new(Stop::default());
    let work_stop = stop.clone();
    let owned = connection.clone();
    connection.metadata().spawn(async move {
        let result = match owned.new_session().await {
            Err(error) => Err(ApplyError::Connect(error)),
            Ok(session) => {
                let work = Work {
                    session,
                    plan,
                    events: tx.clone(),
                    stop: work_stop,
                    applied: 0,
                };
                work.run(baseline).await
            }
        };
        let _ = tx.send(ApplyEvent::Done(result)).await;
    });
    Apply { events, stop }
}

struct Work {
    session: Session,
    plan: Plan,
    events: async_channel::Sender<ApplyEvent>,
    stop: Arc<Stop>,
    applied: usize,
}

impl Work {
    async fn run(mut self, baseline: Option<Baseline>) -> Result<Applied, ApplyError> {
        let mut baseline = baseline;
        for group in self.plan.transactions() {
            if self.plan.steps[group.start].alone {
                if let Some(baseline) = baseline.take() {
                    self.begin().await?;
                    self.compare(&baseline).await?;
                    self.commit(self.applied).await?;
                }
                self.step(group.start).await?;
                self.applied = group.end;
                continue;
            }
            self.begin().await?;
            if let Some(baseline) = baseline.take() {
                self.compare(&baseline).await?;
            }
            for step in group.clone() {
                self.step(step).await?;
            }
            self.commit(group.end).await?;
        }
        Ok(Applied)
    }

    async fn begin(&self) -> Result<(), ApplyError> {
        self.own("begin").await?;
        if let Some(prepare) = self.session.driver().dialect().prepare_saving() {
            self.own(prepare).await?;
        }
        Ok(())
    }

    async fn commit(&mut self, applied: usize) -> Result<(), ApplyError> {
        if let Err(error) = self.session.fetch("commit").await {
            // Without an answer, nobody knows whether it still got through.
            let uncertain = self.session.is_closed();
            self.undo().await;
            return Err(ApplyError::Failed {
                applied: self.applied,
                step: None,
                error,
                uncertain,
            });
        }
        self.applied = applied;
        Ok(())
    }

    /// Fails if the objects aren't what they were.
    async fn compare(&self, baseline: &Baseline) -> Result<(), ApplyError> {
        let started = Instant::now();
        let (is_gone, read) = loop {
            let error = match self.read(baseline).await? {
                Ok(read) => break read,
                Err(error) => error,
            };
            // Reading waits for nobody, see `prepare` of the Postgres driver.
            // In a transaction, it can't try again by itself.
            let is_busy = matches!(error.code.as_deref(), Some("55P03" | "40P01"));
            if !is_busy || started.elapsed() > PATIENCE || self.is_stopped() {
                return Err(self.failed(None, error).await);
            }
            self.own("rollback").await?;
            tokio::time::sleep(PAUSE).await;
            self.begin().await?;
        };
        let (old, new) = (baseline.catalog.clone(), Arc::new(read));
        let other = new.clone();
        // Large catalogs take a moment to compare.
        let same = tokio::task::spawn_blocking(move || same_objects(&old, &other)).await;
        if is_gone || !same.unwrap_or(false) {
            self.undo().await;
            return Err(ApplyError::Changed(new));
        }
        // What somebody wrote can use names without their schema.
        let dialect = self.session.driver().dialect();
        if let Some(sql) = dialect.ddl().and_then(|ddl| ddl.usual_names()) {
            self.own(sql).await?;
            // That was undone too.
            if let Some(prepare) = dialect.prepare_saving() {
                self.own(prepare).await?;
            }
        }
        Ok(())
    }

    fn is_stopped(&self) -> bool {
        self.stop.state.lock().is_ok_and(|state| state.1)
    }

    /// Locks and reads the objects of the baseline. The first value is whether
    /// they are gone. The inner error leaves the transaction open.
    async fn read(
        &self,
        baseline: &Baseline,
    ) -> Result<Result<(bool, Catalog), QueryError>, ApplyError> {
        let ddl = self.session.driver().dialect().ddl();
        let lock = baseline.what.only.as_ref();
        let lock = lock.and_then(|object| ddl?.lock(object));
        let mut is_gone = false;
        if let Some(lock) = lock
            && let Err(error) = self.session.fetch(&lock).await
        {
            // It may be gone altogether.
            if self.session.is_closed() || error.code.as_deref() != Some("42P01") {
                return Ok(Err(error));
            }
            self.own("rollback").await?;
            self.own("begin").await?;
            is_gone = true;
        }
        let driver = self.session.driver();
        let read = driver.introspect(&self.session, &baseline.what).await;
        Ok(read.map(|read| (is_gone, read)))
    }

    async fn step(&self, ix: usize) -> Result<(), ApplyError> {
        let _ = self.events.send(ApplyEvent::Step(ix)).await;
        let query = Arc::new(self.session.run(Request {
            sql: self.plan.steps[ix].step.sql.clone(),
            origin: Origin::App,
            page: usize::MAX,
            begin: None,
        }));
        let events = query.events();
        if let Ok(mut state) = self.stop.state.lock() {
            if state.1 {
                query.cancel();
            }
            state.0 = Some(query);
        }
        let mut result = Err(QueryError::new("The connection was closed."));
        while let Ok(event) = events.recv().await {
            match event {
                QueryEvent::Failed(error) => result = Err(error),
                QueryEvent::Finished { .. } => result = Ok(()),
                _ => {}
            }
        }
        if let Ok(mut state) = self.stop.state.lock() {
            state.0 = None;
        }
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(self.failed(Some(ix), error).await),
        }
    }

    /// Runs a statement that isn't part of the plan.
    async fn own(&self, sql: &str) -> Result<(), ApplyError> {
        match self.session.fetch(sql).await {
            Ok(_) => Ok(()),
            Err(error) => Err(self.failed(None, error).await),
        }
    }

    async fn failed(&self, step: Option<usize>, error: QueryError) -> ApplyError {
        // Alone, a step is final the moment the server has finished it.
        let alone = step.is_some_and(|ix| self.plan.steps[ix].alone);
        let uncertain = alone && self.session.is_closed();
        self.undo().await;
        ApplyError::Failed {
            applied: self.applied,
            step,
            error,
            uncertain,
        }
    }

    async fn undo(&self) {
        if self.session.transaction() != TransactionState::None {
            // If this fails, the connection is gone, and the server takes
            // everything back by itself.
            let _ = self.session.fetch("rollback").await;
        }
    }
}
