//! The session that controls the call, through the functions of the extension.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Deserialize;
use tokio::sync::Mutex;

use super::literal;
use crate::{
    Connection, QueryError, Rows, Session,
    debug::{Breakpoint, Variable},
};

/// Characters of a value that are read.
const SHOWN: usize = 10_000;

/// The extension doesn't reset `errno` before it reads from us. If that still
/// says "interrupted" from something earlier, and we go away, the target
/// reads forever, and not even ending its session helps. Setting a variable
/// that doesn't exist to a number that is too large leaves "out of range"
/// there.
const SET_ERRNO: &str = "'x.99999999999999999999999', 0, 'NULL'";

/// Nothing may interrupt this session while it waits for the target, or the
/// extension gives up. So no timer may run in it. The messages would only be
/// about what ends on purpose.
const SETTINGS: &str = "set statement_timeout = 0; set lock_timeout = 0; \
     set idle_in_transaction_session_timeout = 0; set idle_session_timeout = 0; \
     set client_connection_check_interval = 0; \
     set log_min_messages = fatal; set log_min_error_statement = panic; \
     set tcp_keepalives_idle = 30; set tcp_keepalives_interval = 10; \
     set tcp_keepalives_count = 3";

/// The first half of an advisory lock whose second is the number of a target.
const MARK: i32 = 0x0077_6b64;

/// Longer than any command that the target answers at once.
const LONG: Duration = Duration::from_millis(250);

/// The target waits after each command, and has to be left in order before we
/// go away. Whoever has this knows that no command is on its way.
pub type Quiet = Arc<Mutex<()>>;

#[derive(Clone)]
pub struct Proxy {
    session: Session,
    listener: i64,
    pid: i32,
    quiet: Quiet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Into,
    Over,
    Continue,
}

/// Where the target waits, and what is there.
#[derive(Debug, Default)]
pub struct Place {
    /// Innermost first.
    pub frames: Vec<RawFrame>,
    pub variables: Vec<RawVariable>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawFrame {
    pub name: String,
    pub routine: u32,
    pub line: usize,
    #[serde(default)]
    pub arguments: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawVariable {
    pub name: String,
    pub line: usize,
    pub is_constant: bool,
    pub type_name: Option<String>,
    pub value: Option<String>,
    pub length: Option<usize>,
    pub hash: Option<String>,
}

impl RawVariable {
    pub fn describe(self, arguments: &[String], has_changed: bool) -> Variable {
        let is_argument =
            self.line == 0 && (self.name.starts_with('$') || arguments.contains(&self.name));
        Variable {
            is_argument,
            has_changed,
            // The extension reads these as parts of the name.
            can_set: !self.is_constant && !self.name.contains(['.', '=', ':']),
            is_cut: self.length.is_some_and(|length| length > SHOWN),
            // It writes NULL as this text, too.
            value: self.value.filter(|value| value != "NULL"),
            type_name: self.type_name.unwrap_or_default(),
            line: self.line,
            name: self.name,
        }
    }
}

/// Whether a signal, such as for new settings of the server or a database that
/// was created or dropped, made the proxy give up waiting. The target knows nothing of that.
pub fn was_interrupted(error: &QueryError) -> bool {
    error.message.contains("select() failed")
}

/// Whether the answer to an interrupted step can still be read. It comes in two
/// parts, about 40 ms apart. After an interruption between them the extension
/// would take the second for the length of the next answer, and wait forever.
/// That is only unlikely where the target has been busy for much longer.
fn can_recover(error: &QueryError, began: Instant) -> bool {
    was_interrupted(error) && began.elapsed() > LONG
}

fn garbled() -> QueryError {
    QueryError::new("The debugger of the server gave an answer that makes no sense.")
}

impl Proxy {
    pub async fn open(connection: &Connection, quiet: Quiet) -> Result<Self, QueryError> {
        let gone = |error: crate::ConnectError| QueryError::new(error.to_string());
        // A timer that is running already isn't stopped by the settings.
        let rows = connection
            .metadata()
            .fetch(
                "select quote_ident(nspname), \
                 current_setting('client_connection_check_interval') \
                 from pg_extension join pg_namespace n on n.oid = extnamespace \
                 where extname = 'pldbgapi'",
            )
            .await?;
        let Some(row) = rows.iter().next() else {
            return Err(QueryError::new(
                "The extension pldbgapi isn't in this database.",
            ));
        };
        let session = match row.text(1) {
            "0" => connection.new_session().await,
            _ => {
                connection
                    .new_session_with("-c client_connection_check_interval=0")
                    .await
            }
        };
        let session = session.map_err(gone)?;
        // Outside of a transaction, the server starts a timer for its
        // statistics whenever the session has nothing to do.
        session.fetch("begin").await?;
        session.fetch(SETTINGS).await?;
        // Its functions look for their own types there.
        let schema = row.text(0);
        session
            .fetch(&format!("set search_path = {schema}"))
            .await?;
        let rows = session
            .fetch("select pldbg_create_listener(), pg_backend_pid()")
            .await?;
        session.fetch("savepoint calm").await?;
        let row = rows.iter().next().ok_or_else(garbled)?;
        Ok(Self {
            session,
            listener: row.parse(0).ok_or_else(garbled)?,
            pid: row.parse(1).ok_or_else(garbled)?,
            quiet,
        })
    }

    /// Ends the session, and returns once its breakpoints are gone.
    pub async fn close(self, connection: &Connection) -> Result<(), QueryError> {
        let sql = format!("select pg_terminate_backend({}, 2000)", self.pid);
        connection.metadata().fetch(&sql).await.map(drop)
    }

    /// Runs a statement without leaving the transaction if it fails.
    async fn ask(&self, sql: &str) -> Result<Rows, QueryError> {
        let result = self.session.fetch(sql).await;
        if result.is_err() && !self.session.is_closed() {
            self.session.fetch("rollback to calm").await?;
        }
        result
    }

    /// Runs one that ends soon, and isn't left alone before that.
    async fn ask_quickly(&self, sql: &str) -> Result<Rows, QueryError> {
        let _quiet = self.quiet.lock().await;
        self.ask(sql).await
    }

    /// Makes one session, or any, stop at a line, or at the first statement
    /// with -1. The breakpoint goes away with this session. Those from before
    /// a target attaches can also be [dropped](Self::disarm).
    pub async fn arm(&self, routine: u32, key: i64, pid: Option<i32>) -> Result<(), QueryError> {
        let pid = pid.map_or("null".to_owned(), |pid| pid.to_string());
        let sql = format!(
            "select pldbg_set_global_breakpoint({}, {routine}, {key}, {pid})",
            self.listener
        );
        self.ask_quickly(&sql).await.map(drop)
    }

    /// The target got a copy of the breakpoints when it attached, and only
    /// looks at that.
    pub async fn disarm(&self, routine: u32, key: i64) -> Result<(), QueryError> {
        let sql = format!(
            "select pldbg_drop_breakpoint({}, {routine}, {key})",
            self.listener
        );
        self.ask_quickly(&sql).await.map(drop)
    }

    /// Waits for a session to run into a breakpoint, and returns its number.
    /// The server only notices that we are gone when a statement ends, so none
    /// takes longer than `round`.
    ///
    /// Without a `rest` after it, only short things may follow.
    pub async fn attach(&self, round: Duration, rest: bool) -> Result<i32, QueryError> {
        let round = round.as_millis();
        self.session
            .fetch(&format!("set statement_timeout = {round}"))
            .await?;
        self.session.fetch("savepoint calm").await?;
        // The round may end right after somebody came. The number is lost then,
        // and they would wait for us forever. But a lock on it stays.
        let sql = format!(
            "select pg_try_advisory_lock_shared({MARK}, pldbg_wait_for_target({}))",
            self.listener
        );
        let pid = loop {
            match self.ask(&sql).await {
                Ok(_) => break self.marked().await?.ok_or_else(garbled)?,
                Err(error) if error.code.as_deref() == Some("57014") => {
                    if let Some(pid) = self.marked().await? {
                        break pid;
                    }
                }
                Err(error) => return Err(error),
            }
        };
        self.session.fetch("set statement_timeout = 0").await?;
        self.session
            .fetch("select pg_advisory_unlock_all()")
            .await?;
        self.session.fetch("savepoint calm").await?;
        // A timer that isn't needed any more still goes off.
        if rest {
            let rest = format!("select pg_sleep({round} / 1000.0 + 0.02)");
            self.session.fetch(&rest).await?;
        }
        Ok(pid)
    }

    /// The number of the target that [`Self::attach`] left a lock on.
    async fn marked(&self) -> Result<Option<i32>, QueryError> {
        let sql = format!(
            "select objid from pg_locks where locktype = 'advisory' \
             and pid = pg_backend_pid() and classid = {MARK} and objsubid = 2"
        );
        let rows = self.session.fetch(&sql).await?;
        Ok(rows.iter().next().and_then(|row| row.parse(0)))
    }

    /// Where the target stopped first.
    pub async fn first_stop(&self) -> Result<Breakpoint, QueryError> {
        self.place(&format!("pldbg_wait_for_breakpoint({})", self.listener))
            .await
    }

    /// Lets the target go on, and waits until it stops again.
    pub async fn step(&self, step: Move) -> Result<Breakpoint, QueryError> {
        let function = match step {
            Move::Into => "pldbg_step_into",
            Move::Over => "pldbg_step_over",
            Move::Continue => "pldbg_continue",
        };
        let began = Instant::now();
        let result = self.place(&format!("{function}({})", self.listener)).await;
        match result {
            Err(error) if can_recover(&error, began) => self.recover().await,
            result => result,
        }
    }

    /// The answer to the interrupted question is still to come. Another one
    /// gets it instead, and leaves its own answer to a third.
    async fn recover(&self) -> Result<Breakpoint, QueryError> {
        let again = format!("pldbg_select_frame({}, 0)", self.listener);
        let place = loop {
            let began = Instant::now();
            match self.place(&again).await {
                Err(error) if can_recover(&error, began) => {}
                result => break result?,
            }
        };
        let rest = format!("select * from pldbg_get_breakpoints({})", self.listener);
        self.ask_quickly(&rest).await?;
        Ok(place)
    }

    async fn place(&self, call: &str) -> Result<Breakpoint, QueryError> {
        let sql = format!("select func::int8, linenumber from {call}");
        let rows = self.ask(&sql).await?;
        let row = rows.iter().next().ok_or_else(garbled)?;
        let line: usize = row.parse(1).ok_or_else(garbled)?;
        Ok(Breakpoint {
            routine: row.parse(0).ok_or_else(garbled)?,
            // Here it counts from 0, everywhere else from 1.
            line: line.saturating_sub(1),
        })
    }

    /// Reads the variables of a frame, which must be one that
    /// [was seen](super::track::Track::is_seen).
    pub async fn frame(&self, frame: usize) -> Result<Place, QueryError> {
        let listener = self.listener;
        let quiet = self.quiet.lock().await;
        self.place(&format!("pldbg_select_frame({listener}, {frame})"))
            .await?;
        drop(quiet);
        self.look().await
    }

    /// Reads the call stack and the variables of the frame that is selected,
    /// which is the innermost after each stop.
    pub async fn look(&self) -> Result<Place, QueryError> {
        let listener = self.listener;
        let rows = self
            .ask_quickly(&format!(
                "select (select json_agg(json_build_object('name', targetname, \
                 'routine', func::int8, 'line', linenumber, 'arguments', args) order by level) \
                 from pldbg_get_stack({listener})), \
                 (select json_agg(json_build_object('name', name, 'line', linenumber, \
                 'is_constant', isconst, 'type_name', format_type(dtype, null), \
                 'value', left(value, {SHOWN}), 'length', length(value), \
                 'hash', hashtextextended(value, 0)::text)) \
                 from pldbg_get_variables({listener}))"
            ))
            .await?;
        let row = rows.iter().next().ok_or_else(garbled)?;
        let frames = serde_json::from_str(row.get(0).unwrap_or("[]"));
        let variables = serde_json::from_str(row.get(1).unwrap_or("[]"));
        let place = Place {
            frames: frames.map_err(|_| garbled())?,
            variables: variables.map_err(|_| garbled())?,
        };
        match place.frames.is_empty() {
            true => Err(garbled()),
            false => Ok(place),
        }
    }

    /// Makes it safe for the target that we go away.
    pub async fn settle(&self) -> Result<(), QueryError> {
        let sql = format!("select pldbg_deposit_value({}, {SET_ERRNO})", self.listener);
        self.ask_quickly(&sql).await.map(drop)
    }

    /// Returns whether the value fits the variable.
    pub async fn set(
        &self,
        name: &str,
        line: usize,
        value: Option<&str>,
    ) -> Result<bool, QueryError> {
        // It evaluates the text as an expression.
        let expression = value.map_or("NULL".to_owned(), literal);
        let sql = format!(
            "select pldbg_deposit_value({}, {}, {}, {})",
            self.listener,
            literal(name),
            if line == 0 { -1 } else { line as i64 },
            literal(&expression)
        );
        let rows = self.ask_quickly(&sql).await?;
        Ok(rows.iter().next().is_some_and(|row| row.bool(0)))
    }

    /// Makes the call fail where it waits.
    pub async fn abort(&self) -> Result<(), QueryError> {
        let sql = format!("select pldbg_abort_target({})", self.listener);
        self.session.fetch(&sql).await.map(drop)
    }
}
