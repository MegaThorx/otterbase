//! Going through a routine step by step while the server runs it.
//!
//! A driver that can do this implements [`Debugger`] and returns it from
//! [`Driver::debugger`](crate::Driver::debugger). [`Debugger::start`] gives
//! back a [`Debugging`], which takes [`Command`]s and tells what happens as
//! [`Event`]s. Dropping it ends everything on the server in good order.

use std::{
    collections::BTreeSet,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use async_channel::{Receiver, Sender, unbounded};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::{Connection, QueryError, QueryEvent, Session, catalog::Routine};

#[async_trait]
pub trait Debugger: Send + Sync {
    /// Whether it can step through a routine of this kind and language.
    fn can_debug(&self, routine: &Routine) -> bool;

    /// What the server still lacks, if anything.
    async fn readiness(&self, session: &Session) -> Result<Readiness, QueryError>;

    /// The code of a routine by its number in the catalog. `None` if it is
    /// gone.
    async fn source(&self, session: &Session, id: u32) -> Result<Option<Source>, QueryError>;

    /// Starts at once, on sessions of its own. A problem arrives as
    /// [`Event::Ended`].
    fn start(&self, connection: &Connection, plan: Plan) -> Debugging;
}

/// Whether a server can debug, and what to do if not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Readiness {
    /// The server is older than what is supported, which starts here.
    pub needs_version: Option<u32>,
    /// The files of the extension are on the server.
    pub available: bool,
    /// The extension was created in this database.
    pub installed: bool,
    /// The library was loaded when the server started. `None` if this user
    /// isn't allowed to know.
    pub preloaded: Option<bool>,
    /// The user has the rights that debugging takes.
    pub allowed: bool,
    pub user: String,
    pub database: String,
    /// Creates the extension.
    pub install: String,
    /// The line of the server's settings that loads the library.
    pub setting: String,
}

impl Readiness {
    /// A library that may or may not be loaded doesn't count as a problem.
    pub fn is_ready(&self) -> bool {
        self.needs_version.is_none()
            && self.installed
            && self.allowed
            && self.preloaded != Some(false)
    }
}

/// The code of a routine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    pub id: u32,
    /// `schema.name(types)`.
    pub name: String,
    /// As the server counts lines, the first is 1.
    pub text: String,
    /// Lines on which a statement starts, where it can stop.
    pub lines: BTreeSet<usize>,
    /// The line of the statement that always runs first.
    pub first: Option<usize>,
    /// Called by a trigger, not by a statement.
    pub is_trigger: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Breakpoint {
    /// [`Source::id`].
    pub routine: u32,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// Runs this statement, which calls the routine.
    Call {
        sql: String,
        /// Asks at the end whether to keep what it did. Without it, every
        /// change stays.
        in_transaction: bool,
    },
    /// Waits until any other session calls the routine, again and again.
    Wait,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The routine that is debugged, as [`Source::id`].
    pub routine: u32,
    pub launch: Launch,
    pub breakpoints: BTreeSet<Breakpoint>,
    /// Stops before the first statement, whether there is a breakpoint or not.
    pub stop_at_first: bool,
    /// How many rows of a result to show.
    pub page: usize,
}

/// One step that comes before the last one is over counts after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// To the next statement, also if that is in another routine.
    StepInto,
    /// To the next statement of this routine or its caller.
    StepOver,
    /// To the next statement of the caller.
    StepOut,
    /// To the next breakpoint.
    Continue,
    /// Shows the variables of another caller, 0 for the innermost.
    SelectFrame(usize),
    SetValue {
        name: String,
        /// [`Variable::line`].
        line: usize,
        /// `None` for NULL.
        value: Option<String>,
    },
    /// Replaces all breakpoints. While the routine runs, new ones count from
    /// the next stop on.
    SetBreakpoints(BTreeSet<Breakpoint>),
    /// Keeps what the call did, after [`Event::CallEnded`].
    Keep,
    Undo,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frame {
    pub routine: u32,
    pub name: String,
    pub line: usize,
    /// What it was called with, as the server writes it.
    pub arguments: String,
    /// Whether its variables can be read without harm.
    pub is_readable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub type_name: String,
    /// `None` for NULL.
    pub value: Option<String>,
    /// Only the start of the value is here.
    pub is_cut: bool,
    pub is_argument: bool,
    pub can_set: bool,
    /// Since the last stop.
    pub has_changed: bool,
    /// Where it was declared, 0 for what comes from outside the code.
    pub line: usize,
}

/// Where a routine stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stop {
    /// Innermost first.
    pub frames: Vec<Frame>,
    /// The frame the variables belong to.
    pub frame: usize,
    pub variables: Vec<Variable>,
    /// Variables whose values the server doesn't give out.
    pub unreadable: Vec<String>,
    pub can_step_out: bool,
}

/// Another session that called the routine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caller {
    pub pid: i32,
    pub user: String,
    pub program: String,
    pub statement: String,
}

#[derive(Debug)]
pub enum Event {
    /// Until another session calls the routine.
    Waiting,
    /// Another session called it, and waits for us from now on.
    Attached(Caller),
    Running,
    /// It will stop here. The rest follows with [`Event::Stopped`].
    Reached(Breakpoint),
    /// Comes before the first stop in a routine.
    Source(Source),
    Stopped(Stop),
    /// Something that was asked for didn't work, but everything goes on.
    Refused(String),
    /// Rows and messages of the call.
    Query(QueryEvent),
    CallEnded(CallEnd),
    /// Always the last, with the reason if that was a problem.
    Ended(Option<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallEnd {
    pub error: Option<QueryError>,
    /// Where the error happened, if that is in a routine whose source was
    /// sent.
    pub place: Option<Breakpoint>,
    /// Waits for [`Command::Keep`] or [`Command::Undo`].
    pub is_undecided: bool,
    /// It stopped at least once.
    pub has_stopped: bool,
}

/// A routine that is being debugged. Dropping it stops the call and undoes
/// what it did, or lets go of the session that called.
pub struct Debugging {
    commands: Sender<Command>,
    events: Receiver<Event>,
    stop: watch::Sender<bool>,
}

impl Debugging {
    pub fn events(&self) -> Receiver<Event> {
        self.events.clone()
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.try_send(command);
    }

    /// Ends it. The last event says when that is done.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
}

impl Drop for Debugging {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The driver's side of [`Debugging`].
pub(crate) struct Controls {
    pub commands: Receiver<Command>,
    pub events: Sender<Event>,
    pub stop: watch::Receiver<bool>,
    _alive: Alive,
}

pub(crate) fn controls() -> (Debugging, Controls) {
    let (commands, received) = unbounded();
    let (sent, events) = unbounded();
    let (stop, stopped) = watch::channel(false);
    let controls = Controls {
        commands: received,
        events: sent,
        stop: stopped,
        _alive: Alive::new(&stop),
    };
    let debugging = Debugging {
        commands,
        events,
        stop,
    };
    (debugging, controls)
}

/// Everything that is being debugged by this process.
static ALIVE: Mutex<Vec<(u64, watch::Sender<bool>)>> = Mutex::new(Vec::new());
static ENDED: Condvar = Condvar::new();

fn alive() -> MutexGuard<'static, Vec<(u64, watch::Sender<bool>)>> {
    ALIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// On the list for as long as it exists.
struct Alive(u64);

impl Alive {
    fn new(stop: &watch::Sender<bool>) -> Self {
        let mut all = alive();
        let id = all.last().map_or(0, |(id, _)| id + 1);
        all.push((id, stop.clone()));
        Self(id)
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        alive().retain(|(id, _)| *id != self.0);
        ENDED.notify_all();
    }
}

/// Ends everything that is being debugged, and waits until the server is left
/// in order, but not longer than `limit`. For the moment before the process
/// ends.
pub fn stop_all(limit: Duration) -> bool {
    let all = alive();
    for (_, stop) in all.iter() {
        stop.send_replace(true);
    }
    let ended = ENDED.wait_timeout_while(all, limit, |all| !all.is_empty());
    let (all, _) = ended.unwrap_or_else(PoisonError::into_inner);
    all.is_empty()
}
