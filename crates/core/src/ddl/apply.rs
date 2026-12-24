//! Runs a plan, and says exactly how far it got.

use std::{
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{DdlWriter, Plan, Rescue, design::same_objects};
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
        error: Box<QueryError>,
        /// The connection broke at a moment when the server may have finished
        /// the steps after those or not.
        uncertain: bool,
        /// Steps before the one that failed had taken something away, and this
        /// is how putting it back went. If it worked, `applied` doesn't count
        /// them.
        restored: Option<Result<(), QueryError>>,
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
            error: QueryError::new("The connection was closed.").into(),
            uncertain: true,
            restored: None,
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
                    ddl: owned.dialect().ddl_for(session.server()),
                    connection: owned.clone(),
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
    connection: Connection,
    ddl: Option<&'static dyn DdlWriter>,
    session: Session,
    plan: Plan,
    events: async_channel::Sender<ApplyEvent>,
    stop: Arc<Stop>,
    applied: usize,
}

impl Work {
    async fn run(mut self, baseline: Option<Baseline>) -> Result<Applied, ApplyError> {
        let mut baseline = baseline;
        if let Some(sql) = self.for_session() {
            self.own(sql).await?;
        }
        for group in self.plan.transactions() {
            let first = &self.plan.steps[group.start];
            if first.alone && first.session && self.for_session().is_none() {
                // Changes nothing yet, and what follows can still be compared
                // in the transaction that does.
                self.step(group.start).await?;
                continue;
            }
            if first.alone {
                if let Some(baseline) = baseline.take() {
                    self.begin().await?;
                    self.compare(&baseline).await?;
                    self.commit(self.applied).await?;
                }
                let around = self.ddl.and_then(|ddl| {
                    let step = &self.plan.steps[group.start].step;
                    ddl.around(step)
                });
                if let Some((before, _)) = around {
                    self.own(before).await?;
                }
                self.step(group.start).await?;
                self.applied = group.end;
                if let Some((_, after)) = around {
                    self.own(after).await?;
                }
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

    /// Set if no step can be taken back, so that transactions are only for
    /// reading.
    fn for_session(&self) -> Option<&'static str> {
        self.ddl.and_then(|ddl| ddl.for_session())
    }

    async fn begin(&self) -> Result<(), ApplyError> {
        let begin = self.session.driver().dialect().begin_writing();
        self.own(begin).await?;
        if let (Some(prepare), None) = (
            self.session.driver().dialect().prepare_saving(),
            self.for_session(),
        ) {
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
                error: error.into(),
                uncertain,
                restored: None,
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
        if let Some(sql) = self.ddl.and_then(|ddl| ddl.usual_names()) {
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
        let ddl = self.ddl;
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
        let mut found = 0;
        while let Ok(event) = events.recv().await {
            match event {
                QueryEvent::Failed(error) => result = Err(error),
                QueryEvent::Finished { .. } => result = Ok(()),
                QueryEvent::Rows(batch) => found += batch.rows(),
                _ => {}
            }
        }
        if let Ok(mut state) = self.stop.state.lock() {
            state.0 = None;
        }
        if let (Ok(()), Some(message)) = (&result, &self.plan.steps[ix].must_be_empty)
            && found > 0
        {
            result = Err(QueryError::new(message));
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
        let mut uncertain = alone && self.session.is_closed();
        self.undo().await;
        let mut applied = self.applied;
        let rescue = step.and_then(|ix| self.plan.steps[ix].rescue.as_ref());
        let restored = match rescue {
            None => None,
            Some(rescue) => {
                let result = self.restore(rescue).await;
                if result.is_ok() {
                    // What was in doubt couldn't be put back if it were there.
                    uncertain = false;
                    let mut left = rescue.steps;
                    while left > 0 && applied > 0 {
                        applied -= 1;
                        left -= usize::from(!self.plan.steps[applied].session);
                    }
                }
                Some(result)
            }
        };
        ApplyError::Failed {
            applied,
            step,
            error: error.into(),
            uncertain,
            restored,
        }
    }

    /// On another connection if this one is gone.
    async fn restore(&self, rescue: &Rescue) -> Result<(), QueryError> {
        let fresh = match self.session.is_closed() {
            false => None,
            true => {
                let session = self.connection.new_session().await;
                Some(session.map_err(|error| QueryError::new(error.to_string()))?)
            }
        };
        let session = fresh.as_ref().unwrap_or(&self.session);
        for sql in &rescue.sql {
            session.fetch(sql).await?;
        }
        Ok(())
    }

    async fn undo(&self) {
        if self.session.transaction() != TransactionState::None {
            // If this fails, the connection is gone, and the server takes
            // everything back by itself.
            let _ = self.session.fetch("rollback").await;
        }
    }
}
