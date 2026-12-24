//! Runs one debugging session from start to end.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

use tokio::time::{MissedTickBehavior, interval, timeout};

use super::{
    Code,
    proxy::{Move, Place, Proxy, Quiet, RawVariable, was_interrupted},
    read,
    track::Track,
};
use crate::{
    Connection, Origin, Query, QueryError, QueryEvent, Request, Session, TransactionState,
    debug::{
        Breakpoint, CallEnd, Caller, Command, Controls, Event, Frame, Launch, Plan, Source, Stop,
    },
};

/// Nothing ends the call by surprise while someone looks at it.
const NO_LIMITS: &str = "set statement_timeout = 0; set lock_timeout = 0; \
     set idle_in_transaction_session_timeout = 0; set idle_session_timeout = 0; \
     set max_parallel_workers_per_gather = 0; \
     set tcp_keepalives_idle = 30; set tcp_keepalives_interval = 10; \
     set tcp_keepalives_count = 3";

/// Makes a session notice soon that its client is gone, also while it runs.
/// Not every system can do that.
const NOTICE_LOSS: &str = "set client_connection_check_interval = '2s'";

/// Does nothing, so a read-only session may run it, too. The extension knows
/// such a block as function 0.
pub const NOTHING: &str = "do 'begin perform 1; end'";

const NO_ROOM: &str = "The server has no room for another debugging session, so nothing ran. Its \
    debugger only has room for 50, and doesn't notice when some of them end. An administrator has \
    to restart the server.";

/// How often to look whether the call of another session is over.
const LOOK: Duration = Duration::from_millis(500);

/// A step that was interrupted can go on. A list of variables that was only read
/// in part can't, as the rest of it would pass for the next answer.
const INTERRUPTED: &str = "The debugger of the server was interrupted. That can happen when \
     somebody creates or drops a database, for example. Start it again.";

/// How long one try to attach takes, for our own call and for that of others.
const OUR_ROUND: Duration = Duration::from_millis(100);
const THEIR_ROUND: Duration = Duration::from_millis(500);

/// The server only has room for 20 breakpoints of everyone. This many callers
/// can have one of their own, so that the rest is left for the user.
const MOST_CALLERS: usize = 6;

/// Every stop takes a while, also one that nobody asked for. After this many
/// starts of a caller during one step, it isn't worth it any more.
const MOST_STARTS: usize = 5;

/// How long to wait for the next command before the target is left in order.
/// Whoever steps quickly shouldn't have to wait for that.
const SETTLE_AFTER: Duration = Duration::from_millis(50);

/// For each step of leaving the server in order.
const PATIENCE: Duration = Duration::from_secs(4);

/// Why it ends before the call does.
type Problem = QueryError;

pub async fn run(connection: Connection, plan: Plan, controls: Controls) {
    let mut stop = controls.stop.clone();
    let quiet = Quiet::default();
    let stopped = quiet.clone();
    let mut actor = Actor {
        breakpoints: plan.breakpoints.clone(),
        connection,
        plan,
        controls,
        quiet,
        proxy: None,
        holder: None,
        pid: None,
        target: None,
        call: None,
        waits: false,
        is_settled: false,
        track: Track::default(),
        first: BTreeSet::new(),
        held: BTreeSet::new(),
        starts: HashMap::new(),
        codes: HashMap::new(),
        values: Values::new(),
        seen: Values::new(),
        has_stopped: false,
        over: None,
        has_place: false,
        next: None,
    };
    let result = tokio::select! {
        biased;
        () = async {
            let _ = stop.wait_for(|stop| *stop).await;
            // A command that is on its way gets its answer.
            let _ = timeout(PATIENCE, stopped.lock()).await;
        } => Ok(()),
        result = actor.drive() => result,
    };
    actor.clean_up().await;
    let reason = result.err().map(|error| match was_interrupted(&error) {
        true => INTERRUPTED.to_owned(),
        false => error.message,
    });
    actor.tell(Event::Ended(reason));
}

/// How far to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Goal {
    Next,
    /// No deeper than this many frames.
    Within(usize),
    Breakpoint,
}

enum Moved {
    Stopped(Breakpoint),
    /// The call is over, for this reason if it was ours.
    Over(Option<QueryError>),
}

/// A routine and a line, as the server knows it.
type Key = (u32, i64);

struct Actor {
    connection: Connection,
    plan: Plan,
    controls: Controls,
    breakpoints: BTreeSet<Breakpoint>,
    quiet: Quiet,
    proxy: Option<Proxy>,
    /// Another session like that. It never talks to the target, and only has
    /// breakpoints, which go away when it does.
    holder: Option<Proxy>,
    /// The session that is debugged.
    pid: Option<i32>,
    /// Our own session for the call.
    target: Option<Session>,
    /// The call, for as long as it runs.
    call: Option<Query>,
    /// The target waits for us at a breakpoint.
    waits: bool,
    /// Nothing bad happens if we go away now.
    is_settled: bool,
    track: Track,
    /// The breakpoints the proxy had when the target attached.
    first: BTreeSet<Key>,
    /// Those of the holder.
    held: BTreeSet<Key>,
    /// How often routines started during this step that nobody waits for.
    starts: HashMap<u32, usize>,
    codes: HashMap<u32, Code>,
    /// The hashes of values before this stop, for telling what has changed.
    values: Values,
    /// Those that were read at this stop.
    seen: Values,
    has_stopped: bool,
    /// The call ended while it was stopped.
    over: Option<Option<QueryError>>,
    /// The target has one of the places for debugged sessions.
    has_place: bool,
    /// A step that was asked for while the last one wasn't over.
    next: Option<Command>,
}

/// The hashes of values by frame, counted from the outermost, and routine.
type Values = BTreeMap<(usize, u32), HashMap<(String, usize), Option<String>>>;

impl Actor {
    fn tell(&self, event: Event) {
        let _ = self.controls.events.try_send(event);
    }

    async fn drive(&mut self) -> Result<(), Problem> {
        self.code(self.plan.routine).await?;
        if !self.codes.contains_key(&self.plan.routine) {
            return Err(QueryError::new("The routine doesn't exist any more."));
        }
        match self.plan.launch.clone() {
            Launch::Call {
                sql,
                in_transaction,
            } => self.call(sql, in_transaction).await,
            Launch::Wait => {
                let target = self.connection.new_session().await;
                let target = target.map_err(|error| QueryError::new(error.to_string()))?;
                self.target = Some(target.clone());
                self.reserve(&target).await?;
                self.release(&target).await;
                self.target = None;
                loop {
                    self.wait_for_call().await?;
                }
            }
        }
    }

    // --- Our own call ---

    async fn call(&mut self, sql: String, in_transaction: bool) -> Result<(), Problem> {
        let target = self.connection.new_session().await;
        let target = target.map_err(|error| QueryError::new(error.to_string()))?;
        self.target = Some(target.clone());
        target.fetch(NO_LIMITS).await?;
        // It would end the transaction, too.
        if target.server().major >= 17 {
            target.fetch("set transaction_timeout = 0").await?;
        }
        self.reserve(&target).await?;
        let _ = target.fetch(NOTICE_LOSS).await;
        self.proxy = Some(Proxy::open(&self.connection, self.quiet.clone()).await?);
        // The others follow at the first stop.
        self.arm_start().await?;
        if in_transaction {
            target.fetch("begin").await?;
        }
        self.tell(Event::Running);
        self.call = Some(target.run(Request {
            sql,
            origin: Origin::User,
            page: self.plan.page,
            begin: None,
        }));
        let error = self.go_through().await?;
        // Nothing listens on the other end any more.
        self.proxy = None;
        self.holder = None;
        self.waits = false;
        let is_open = target.transaction() != TransactionState::None;
        if error.is_some() && is_open {
            target.fetch("rollback").await?;
        }
        let is_undecided = error.is_none() && is_open;
        let place = self.place_of(error.as_ref()).await;
        self.tell(Event::CallEnded(CallEnd {
            error,
            place,
            is_undecided,
            has_stopped: self.has_stopped,
        }));
        while is_undecided && target.transaction() != TransactionState::None {
            tokio::select! {
                command = self.controls.commands.recv() => match command {
                    Ok(Command::Keep) => {
                        target.fetch("commit").await?;
                    }
                    Ok(Command::Undo) => {
                        target.fetch("rollback").await?;
                    }
                    Ok(_) => {}
                    // Cleaning up undoes it.
                    Err(_) => break,
                },
                () = target.closed() => {
                    return Err(QueryError::new(
                        "The connection was lost, so what the call did is undone.",
                    ));
                }
            }
        }
        Ok(())
    }

    /// A session that is debugged needs one of the few places that the
    /// extension has. If there is none, a call would just run without a stop,
    /// with everything it does. So the session takes its place before that,
    /// for a block that does nothing, and keeps it.
    async fn reserve(&mut self, target: &Session) -> Result<(), Problem> {
        let rows = target.fetch("select pg_backend_pid()").await?;
        self.pid = rows.iter().next().and_then(|row| row.parse(0));
        let proxy = Proxy::open(&self.connection, self.quiet.clone()).await?;
        self.proxy = Some(proxy.clone());
        proxy.arm(0, -1, self.pid).await?;
        {
            let mut block = std::pin::pin!(target.fetch(NOTHING));
            let attach = proxy.attach(OUR_ROUND, false);
            tokio::select! {
                pid = attach => { pid?; }
                over = &mut block => {
                    over?;
                    return Err(QueryError::new(NO_ROOM));
                }
            }
            self.has_place = true;
            self.waits = true;
            proxy.first_stop().await?;
            // The timer of the wait may still interrupt this and the next. The
            // target gets both all the same, and nobody needs the answers.
            let _ = proxy.settle().await;
            self.waits = false;
            tokio::select! {
                // Nothing stops it again, so this never answers.
                _ = proxy.step(Move::Continue) => block.await?,
                over = &mut block => over?,
            };
        }
        self.proxy = None;
        proxy.close(&self.connection).await
    }

    /// Gives the place back. The extension only does that when a session
    /// can't reach its proxy. The one from [`Self::reserve`] is gone, and the
    /// session still has its breakpoint for the block.
    async fn release(&mut self, target: &Session) {
        if std::mem::take(&mut self.has_place) {
            // It would write the failure to the log of the server.
            let _ = target.fetch("set log_min_messages = fatal").await;
            let _ = target.fetch(NOTHING).await;
        }
    }

    /// Where in the code an error happened, by the server's own account.
    async fn place_of(&self, error: Option<&QueryError>) -> Option<Breakpoint> {
        let context = error?.context.as_deref()?;
        let ids: Vec<String> = self.codes.keys().map(u32::to_string).collect();
        // Whether it writes the schema depends on the session.
        let sql = format!(
            "select oid, oid::regprocedure::text from pg_proc where oid in ({})",
            ids.join(", ")
        );
        let rows = self.target.as_ref()?.fetch(&sql).await.ok()?;
        let names: Vec<(u32, &str)> = rows
            .iter()
            .filter_map(|row| Some((row.parse(0)?, row.get(1)?)))
            .collect();
        place_in(context, &names)
    }

    // --- The call of another session ---

    async fn wait_for_call(&mut self) -> Result<(), Problem> {
        self.pid = None;
        self.waits = false;
        self.track = Track::default();
        self.has_stopped = false;
        self.first.clear();
        self.held.clear();
        self.values.clear();
        self.seen.clear();
        for old in [self.proxy.take(), self.holder.take()]
            .into_iter()
            .flatten()
        {
            old.close(&self.connection).await?;
        }
        let proxy = Proxy::open(&self.connection, self.quiet.clone()).await?;
        self.proxy = Some(proxy.clone());
        if self.stops_at_first() {
            self.arm_start().await?;
        }
        for Breakpoint { routine, line } in self.breakpoints.clone() {
            self.code(routine).await?;
            let key = self.key(routine, line);
            self.arm_first(key).await?;
        }
        self.tell(Event::Waiting);
        let commands = self.controls.commands.clone();
        let attach = proxy.attach(THEIR_ROUND, true);
        let mut attach = std::pin::pin!(attach);
        let pid = loop {
            tokio::select! {
                biased;
                pid = &mut attach => break pid,
                command = commands.recv() => match command {
                    // It can't be told while it waits, so it starts over.
                    Ok(Command::SetBreakpoints(all)) => {
                        self.breakpoints = all;
                        return Ok(());
                    }
                    Ok(_) => {}
                    Err(_) => return std::future::pending().await,
                },
            }
        };
        let pid = match pid {
            Ok(pid) => pid,
            // Something interrupted it, or the other session was cancelled at
            // that very moment.
            Err(error) if error.code.as_deref() == Some("08006") => return Ok(()),
            Err(error) => return Err(error),
        };
        self.pid = Some(pid);
        self.waits = true;
        let (caller, _) = self.look(pid).await?.unwrap_or_default();
        self.tell(Event::Attached(caller));
        let error = self.go_through().await?;
        self.tell(Event::CallEnded(CallEnd {
            error,
            has_stopped: self.has_stopped,
            ..CallEnd::default()
        }));
        Ok(())
    }

    fn stops_at_first(&self) -> bool {
        self.plan.stop_at_first || self.breakpoints.is_empty()
    }

    /// What the session is doing, and when it began with that. `None` if it
    /// does nothing.
    async fn look(&self, pid: i32) -> Result<Option<(Caller, String)>, Problem> {
        let sql = format!(
            "select coalesce(usename, ''), coalesce(application_name, ''), \
             left(query, 2000), query_start from pg_stat_activity \
             where pid = {pid} and state in ('active', 'fastpath function call')"
        );
        let rows = self.connection.metadata().fetch(&sql).await?;
        Ok(rows.iter().next().map(|row| {
            let caller = Caller {
                pid,
                user: row.text(0).to_owned(),
                program: row.text(1).to_owned(),
                statement: row.text(2).to_owned(),
            };
            (caller, row.text(3).to_owned())
        }))
    }

    // --- Both ---

    /// Goes from stop to stop until the call is over.
    async fn go_through(&mut self) -> Result<Option<QueryError>, Problem> {
        let mut goal = match self.stops_at_first() {
            true => Goal::Next,
            false => Goal::Breakpoint,
        };
        let mut step = None;
        self.next = None;
        loop {
            self.starts.clear();
            let place = loop {
                let at = match self.advance(step).await? {
                    Moved::Stopped(at) => at,
                    Moved::Over(error) => return Ok(error),
                };
                if step.is_none() {
                    self.arm_wanted().await?;
                }
                let is_wanted = self.breakpoints.contains(&at);
                if is_wanted || goal == Goal::Next {
                    self.tell(Event::Reached(at));
                }
                let is_far = !is_wanted && goal == Goal::Breakpoint;
                if !is_far {
                    let place = self.proxy()?.look().await?;
                    let frames = place.frames.iter();
                    self.track
                        .stopped(frames.map(|frame| (frame.routine, frame.line)));
                    let is_there = match goal {
                        Goal::Within(depth) => is_wanted || place.frames.len() <= depth,
                        Goal::Next | Goal::Breakpoint => true,
                    };
                    if is_there {
                        break place;
                    }
                }
                self.pass(at).await?;
                // Callers that were stepped stop again, others go on.
                step = Some(Move::Continue);
            };
            self.has_stopped = true;
            self.is_settled = false;
            self.values.append(&mut self.seen);
            self.show(0, place).await?;
            (step, goal) = self.next_move().await?;
            self.tell(Event::Running);
        }
    }

    /// Goes past a stop that nobody waits for.
    async fn pass(&mut self, at: Breakpoint) -> Result<(), Problem> {
        self.track.passed(at.routine);
        if self.key(at.routine, at.line).1 != -1 {
            return Ok(());
        }
        let starts = self.starts.entry(at.routine).or_default();
        *starts += 1;
        if *starts >= MOST_STARTS {
            self.disarm([(at.routine, -1)].into()).await?;
        }
        Ok(())
    }

    fn proxy(&self) -> Result<Proxy, Problem> {
        self.proxy.clone().ok_or_else(lost)
    }

    /// Lets the target go on, or waits for its first stop, until it stops
    /// again or is done.
    async fn advance(&mut self, step: Option<Move>) -> Result<Moved, Problem> {
        if let Some(over) = self.over.take() {
            self.waits = false;
            return Ok(Moved::Over(over));
        }
        let proxy = self.proxy()?;
        if let Some(step) = step {
            self.track.moves(step != Move::Continue);
        }
        let is_ours = self.call.is_some();
        self.waits = false;
        let moving = async {
            match step {
                Some(step) => proxy.step(step).await,
                None => {
                    if is_ours {
                        proxy.attach(OUR_ROUND, true).await?;
                    }
                    proxy.first_stop().await
                }
            }
        };
        let mut moving = std::pin::pin!(moving);
        let began = match (is_ours, self.pid) {
            (false, Some(pid)) => self.look(pid).await?.map(|(_, began)| began),
            _ => None,
        };
        let events = self.call.as_ref().map(Query::events);
        let commands = self.controls.commands.clone();
        let mut looks = interval(LOOK);
        looks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut hears = true;
        loop {
            tokio::select! {
                biased;
                place = &mut moving => return match place {
                    Ok(place) => {
                        self.waits = true;
                        Ok(Moved::Stopped(place))
                    }
                    Err(error) => self.after_loss(error).await,
                },
                event = next(events.as_ref()) => {
                    if let Some(over) = self.heard(event) {
                        return Ok(Moved::Over(over));
                    }
                }
                command = commands.recv(), if hears => match command {
                    Ok(Command::SetBreakpoints(all)) => self.breakpoints = all,
                    Ok(
                        command @ (Command::StepInto
                        | Command::StepOver
                        | Command::StepOut
                        | Command::Continue),
                    ) => self.next = Some(command),
                    Ok(_) => {}
                    Err(_) => hears = false,
                },
                _ = looks.tick(), if !is_ours => {
                    let Some(pid) = self.pid else { continue };
                    let now = self.look(pid).await?.map(|(_, began)| began);
                    if now.is_some() && now == began {
                        continue;
                    }
                    // It may have called again and wait for us already.
                    match timeout(LOOK, &mut moving).await {
                        Err(_) => return Ok(Moved::Over(None)),
                        Ok(Ok(place)) => {
                            self.waits = true;
                            return Ok(Moved::Stopped(place));
                        }
                        Ok(Err(error)) => return self.after_loss(error).await,
                    }
                }
            }
        }
    }

    /// The target is gone for the proxy, which is no problem if the call
    /// ended at the same time.
    async fn after_loss(&mut self, error: QueryError) -> Result<Moved, Problem> {
        let Some(events) = self.call.as_ref().map(Query::events) else {
            return match error.code.as_deref() {
                Some("08006") => Ok(Moved::Over(None)),
                _ => Err(error),
            };
        };
        let end = async {
            loop {
                if let Some(over) = self.heard(next(Some(&events)).await) {
                    return over;
                }
            }
        };
        match timeout(PATIENCE, end).await {
            Ok(over) => Ok(Moved::Over(over)),
            Err(_) => Err(error),
        }
    }

    /// Passes on what the call says. Returns its outcome once it is over.
    fn heard(&mut self, event: Option<QueryEvent>) -> Option<Option<QueryError>> {
        let Some(event) = event else {
            self.call = None;
            return Some(Some(QueryError::new("The connection was closed.")));
        };
        let over = match &event {
            QueryEvent::Failed(error) => Some(Some(error.clone())),
            QueryEvent::Finished { .. } => Some(None),
            QueryEvent::Paused => {
                // Enough to look at. The rest has to run all the same.
                self.call.iter().for_each(Query::finish);
                None
            }
            _ => None,
        };
        self.tell(Event::Query(event));
        if over.is_some() {
            self.call = None;
        }
        over
    }

    /// Answers commands at a stop until one of them goes on.
    async fn next_move(&mut self) -> Result<(Option<Move>, Goal), Problem> {
        let proxy = self.proxy()?;
        let commands = self.controls.commands.clone();
        let events = self.call.as_ref().map(Query::events);
        let depth = self.track.depth();
        let mut shown = 0;
        loop {
            let command = match self.next.take() {
                Some(next) => Ok(next),
                None => tokio::select! {
                    biased;
                    command = commands.recv() => command,
                    // What it said just before the stop may arrive late.
                    event = next(events.as_ref()) => {
                        self.over = self.heard(event);
                        match self.over {
                            Some(_) => return Ok((Some(Move::Continue), Goal::Breakpoint)),
                            None => continue,
                        }
                    }
                    () = tokio::time::sleep(SETTLE_AFTER), if !self.is_settled => {
                        proxy.settle().await?;
                        self.is_settled = true;
                        continue;
                    }
                },
            };
            let (step, goal) = match command {
                Err(_) => return std::future::pending().await,
                Ok(Command::StepInto) => (Move::Into, Goal::Next),
                Ok(Command::StepOver) => (Move::Over, Goal::Within(depth)),
                Ok(Command::StepOut) if self.track.caller_steps() => {
                    (Move::Continue, Goal::Within(depth - 1))
                }
                Ok(Command::Continue) => (Move::Continue, Goal::Breakpoint),
                Ok(Command::SelectFrame(frame)) => {
                    shown = frame;
                    // The others can be looked at, but not into.
                    if self.track.is_seen(frame) {
                        let place = proxy.frame(frame).await?;
                        self.show(frame, place).await?;
                    }
                    continue;
                }
                Ok(Command::SetValue { name, line, value }) => {
                    if !self.track.is_seen(shown) {
                        continue;
                    }
                    if !proxy.set(&name, line, value.as_deref()).await? {
                        self.tell(Event::Refused(format!(
                            "The value doesn't fit the variable “{name}”."
                        )));
                    }
                    let place = proxy.frame(shown).await?;
                    self.show(shown, place).await?;
                    self.is_settled = false;
                    continue;
                }
                Ok(Command::SetBreakpoints(all)) => {
                    self.breakpoints = all;
                    self.arm_wanted().await?;
                    self.is_settled = false;
                    continue;
                }
                Ok(Command::StepOut | Command::Keep | Command::Undo) => continue,
            };
            // New ones may have come while it ran.
            self.arm_wanted().await?;
            // What it calls next can have this one as a caller.
            self.arm_callers(step == Move::Into).await;
            return Ok((Some(step), goal));
        }
    }

    /// Tells everything about a stop.
    async fn show(&mut self, frame: usize, place: Place) -> Result<(), Problem> {
        for raw in &place.frames {
            self.code(raw.routine).await?;
        }
        let depth = place.frames.len();
        let level = depth.saturating_sub(frame);
        self.values.retain(|(other, _), _| *other <= depth);
        let routine = place.frames.get(frame).map_or(0, |frame| frame.routine);
        let code = self.codes.get(&routine).cloned().unwrap_or_default();
        let before = self.values.get(&(level, routine));
        let mut now = HashMap::new();
        let mut variables = Vec::new();
        for raw in place.variables {
            if code.source.is_trigger && raw.name.starts_with("tg_") && raw.line == 0 {
                continue;
            }
            let key = (raw.name.clone(), raw.line);
            let has_changed = before
                .and_then(|before| before.get(&key))
                .is_some_and(|hash| *hash != raw.hash);
            now.insert(key, raw.hash.clone());
            variables.push(RawVariable::describe(raw, &code.arguments, has_changed));
        }
        self.seen.insert((level, routine), now);
        variables.sort_by_key(|variable| !variable.is_argument);
        let mut unreadable: Vec<String> = code
            .declared
            .into_iter()
            .filter(|name| !variables.iter().any(|variable| variable.name == *name))
            .collect();
        if code.source.is_trigger {
            unreadable.extend(["new", "old", "tg_op", "tg_table_name"].map(str::to_owned));
        }
        let track = &self.track;
        let frames = place.frames.into_iter().enumerate().map(|(ix, raw)| Frame {
            routine: raw.routine,
            name: raw.name,
            line: raw.line,
            arguments: raw.arguments.unwrap_or_default(),
            is_readable: track.is_seen(ix),
        });
        self.tell(Event::Stopped(Stop {
            frames: frames.collect(),
            frame,
            variables,
            unreadable,
            can_step_out: track.caller_steps(),
        }));
        Ok(())
    }

    /// Reads the code of a routine once, and passes it on.
    async fn code(&mut self, routine: u32) -> Result<(), Problem> {
        if self.codes.contains_key(&routine) {
            return Ok(());
        }
        let code = match read(self.connection.metadata(), routine).await? {
            Some(code) => code,
            // Made by the call itself, and not visible to others.
            None if routine != self.plan.routine => Code {
                source: Source {
                    id: routine,
                    ..Source::default()
                },
                ..Code::default()
            },
            None => return Ok(()),
        };
        self.tell(Event::Source(code.source.clone()));
        self.codes.insert(routine, code);
        Ok(())
    }

    // --- Breakpoints ---

    /// The server knows the first statement by another number than its line.
    fn key(&self, routine: u32, line: usize) -> Key {
        let entry = self.codes.get(&routine).and_then(|code| code.entry);
        match entry == Some(line) {
            true => (routine, -1),
            false => (routine, line as i64),
        }
    }

    /// Stops at the start of the routine.
    async fn arm_start(&mut self) -> Result<(), Problem> {
        let main = self.plan.routine;
        let first = self.codes.get(&main).and_then(|code| code.source.first);
        let Some(line) = first else {
            return Err(QueryError::new("The routine has no statement to stop at."));
        };
        self.arm_first(self.key(main, line)).await
    }

    /// Sets a breakpoint before any target is there.
    async fn arm_first(&mut self, key: Key) -> Result<(), Problem> {
        if self.first.contains(&key) {
            return Ok(());
        }
        let result = self.proxy()?.arm(key.0, key.1, self.pid).await;
        result.map_err(|error| refused(&error))?;
        self.first.insert(key);
        self.note(key);
        Ok(())
    }

    fn note(&mut self, key: Key) {
        if key.1 == -1 {
            self.track.arm(key.0);
        }
    }

    /// Sets a breakpoint while the target waits.
    async fn arm(&mut self, key: Key) -> Result<(), Problem> {
        if self.first.contains(&key) || self.held.contains(&key) {
            return Ok(());
        }
        if self.holder.is_none() {
            let holder = Proxy::open(&self.connection, self.quiet.clone()).await?;
            self.holder = Some(holder);
        }
        let holder = self.holder.as_ref().ok_or_else(lost)?;
        let result = holder.arm(key.0, key.1, self.pid).await;
        result.map_err(|error| refused(&error))?;
        self.held.insert(key);
        self.note(key);
        Ok(())
    }

    /// Takes breakpoints away while the target waits.
    async fn disarm(&mut self, keys: BTreeSet<Key>) -> Result<(), Problem> {
        for key in &keys {
            if key.1 == -1 {
                self.track.disarm(key.0);
            }
            if self.first.remove(key) {
                self.proxy()?.disarm(key.0, key.1).await?;
            }
        }
        if self.held.is_disjoint(&keys) {
            return Ok(());
        }
        // They only go away together.
        if let Some(holder) = self.holder.take() {
            holder.close(&self.connection).await?;
        }
        for key in std::mem::take(&mut self.held) {
            if !keys.contains(&key) {
                self.arm(key).await?;
            }
        }
        Ok(())
    }

    /// Makes the breakpoints on the server those that the user wants.
    async fn arm_wanted(&mut self) -> Result<(), Problem> {
        let mut wanted = BTreeSet::new();
        for Breakpoint { routine, line } in self.breakpoints.clone() {
            self.code(routine).await?;
            wanted.insert(self.key(routine, line));
        }
        let all = self.first.union(&self.held);
        // The starts of callers are for reading their variables.
        let old = all.filter(|key| key.1 != -1 && !wanted.contains(key));
        let old = old.copied().collect();
        self.disarm(old).await?;
        for key in wanted {
            if let Err(error) = self.arm(key).await {
                self.tell(Event::Refused(error.message));
                break;
            }
        }
        Ok(())
    }

    /// Sees every start of the callers from now on, so that it stays certain
    /// that they are the same.
    async fn arm_callers(&mut self, with_top: bool) {
        let top = self.track.top().filter(|_| with_top);
        let callers = top.into_iter().chain(self.track.callers());
        let callers: BTreeSet<u32> = callers.take(MOST_CALLERS).collect();
        for routine in callers {
            let code = self.codes.get(&routine);
            if code.is_some_and(|code| code.entry.is_some()) {
                // Without it, there is only less to see.
                let _ = self.arm((routine, -1)).await;
            }
        }
    }

    // --- The end ---

    /// Leaves no session and no breakpoint behind.
    async fn clean_up(&mut self) {
        self.holder = None;
        if let Some(proxy) = self.proxy.take()
            && self.waits
        {
            // The proxy has to go right after, in case the call catches this
            // and runs into the next breakpoint.
            let _ = match self.call.is_some() {
                true => timeout(PATIENCE, proxy.abort()).await,
                false => timeout(PATIENCE, proxy.settle()).await,
            };
        }
        if let Some(call) = self.call.take() {
            let events = call.events();
            if !self.waits {
                call.cancel();
            }
            let over = async { while events.recv().await.is_ok() {} };
            let mut over = std::pin::pin!(over);
            if timeout(PATIENCE, &mut over).await.is_err() {
                call.cancel();
                if timeout(PATIENCE, &mut over).await.is_err()
                    && let Some(pid) = self.pid
                {
                    let end = format!("select pg_terminate_backend({pid})");
                    let _ = timeout(PATIENCE, self.connection.metadata().fetch(&end)).await;
                }
            }
        }
        if let Some(target) = self.target.take()
            && !target.is_closed()
        {
            let end = async {
                if target.transaction() != TransactionState::None {
                    let _ = target.fetch("rollback").await;
                }
                self.release(&target).await;
            };
            let _ = timeout(PATIENCE, end).await;
        }
    }
}

fn lost() -> QueryError {
    QueryError::new("The debugger isn't connected.")
}

fn refused(error: &QueryError) -> QueryError {
    QueryError::new(format!(
        "The server didn't take a breakpoint. It only has room for a few, and only one session \
         can wait for a routine at a time.\n{}",
        error.message
    ))
}

/// The next event of the call, never if there is none.
async fn next(events: Option<&async_channel::Receiver<QueryEvent>>) -> Option<QueryEvent> {
    match events {
        Some(events) => events.recv().await.ok(),
        None => std::future::pending().await,
    }
}

/// Finds the innermost of these routines in what the server says about an
/// error, such as `PL/pgSQL function f(integer) line 3 at RAISE`, in any
/// language.
fn place_in(context: &str, names: &[(u32, &str)]) -> Option<Breakpoint> {
    context.lines().find_map(|text| {
        names.iter().find_map(|(routine, name)| {
            let (before, after) = text.split_once(name)?;
            if !before.is_empty() && !before.ends_with([' ', '«', '“', '"', '„']) {
                return None;
            }
            let digits = after.trim_start_matches(|c: char| !c.is_ascii_digit());
            let end = digits.find(|c: char| !c.is_ascii_digit());
            let line = digits[..end.unwrap_or(digits.len())].parse().ok()?;
            Some(Breakpoint {
                routine: *routine,
                line,
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_line_of_an_error() {
        let names = [(1, "outer_f(integer,text)"), (2, "p.inner_f(integer)")];
        let place = |context| place_in(context, &names).map(|at| (at.routine, at.line));
        assert_eq!(
            place(
                "SQL statement \"SELECT 1/0\"\n\
                 PL/pgSQL function p.inner_f(integer) line 6 at PERFORM\n\
                 PL/pgSQL function outer_f(integer,text) line 11 at assignment"
            ),
            Some((2, 6))
        );
        assert_eq!(
            place("PL/pgSQL-Funktion outer_f(integer,text) Zeile 3 bei RAISE"),
            Some((1, 3))
        );
        assert_eq!(
            place("PL/pgSQL function router_f(integer,text) line 1"),
            None
        );
        assert_eq!(
            place("PL/pgSQL function other_outer_f(integer,text) line 1"),
            None
        );
    }
}
