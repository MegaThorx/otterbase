//! The debugger, against servers with its extension. `scripts/test-debugger
//! up` starts them and prints OTTERBASE_TEST_DEBUGGER. They only have room for
//! a few breakpoints, so the tests run one after another.

mod common;

use std::{
    collections::BTreeSet,
    io::{BufRead as _, BufReader},
    process::{Command as Program, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use common::{block_on, catalogs, fetch, open_url, run};
use otterbase_core::{
    Connection, Core, QueryEvent, Session,
    catalog::Introspect,
    debug::{
        Breakpoint, CallEnd, Command, Debugger, Debugging, Event, Launch, Plan, Source, Stop,
        Variable, stop_all,
    },
};

const SCHEMA: &str = "otter_debug";

/// Line 1 is what follows the quotes on the same line, which is nothing.
const SCRIPT: &str = "
    create extension if not exists pldbgapi;
    drop schema if exists otter_debug cascade;
    create schema otter_debug;
    create table otter_debug.river (id int primary key, name text);
    create function otter_debug.inner_f(n int) returns int language plpgsql as $$
declare
  k int := 1;
  r record;
begin
  k := k + n;
  select 1 as a into r;
  if n < 0 then
    raise exception 'too cold: %', n;
  end if;
  return k;
end $$;
    create function otter_debug.outer_f(a int, inout b text default 'x', out total bigint)
    language plpgsql as $$
declare
  i int;
begin
  total := 0;
  for i in 1..a loop
    total := total + otter_debug.inner_f(i);
    raise notice 'round %', i;
  end loop;
  insert into otter_debug.river values (a, b);
  b := null;
  b := 'done';
end $$;
    create procedure otter_debug.commits() language plpgsql as $$
begin
  insert into otter_debug.river values (100, 'kept');
  commit;
  insert into otter_debug.river values (101, 'also kept');
end $$;
    create function otter_debug.sleeps(s float) returns void language plpgsql as $$
begin
  perform pg_sleep(0.1);
  perform pg_sleep(s);
  perform 1;
end $$;
    create function otter_debug.on_change() returns trigger language plpgsql as $$
begin
  new.name := upper(new.name);
  return new;
end $$;
    create trigger shout before insert or update on otter_debug.river
      for each row when (pg_trigger_depth() = 0) execute function otter_debug.on_change();
";

fn urls() -> Vec<String> {
    let urls = std::env::var("OTTERBASE_TEST_DEBUGGER").unwrap_or_default();
    if urls.is_empty() {
        eprintln!("SKIPPED: OTTERBASE_TEST_DEBUGGER is not set");
    }
    urls.split_whitespace().map(str::to_owned).collect()
}

fn one_at_a_time() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A server with the routines above.
struct Server {
    url: String,
    /// Not part of what is tested, so it doesn't count for what is left.
    watcher: Session,
    connection: Connection,
    core: Core,
}

const NAME: &str = "otter-debugged";

fn open(url: &str) -> (Core, Connection) {
    open_url(url, |profile| {
        let options = &mut profile.params.options;
        options.insert("application_name".into(), NAME.into());
    })
}

fn servers() -> impl Iterator<Item = Server> {
    urls().into_iter().map(|url| {
        let (core, connection) = open(&url);
        let watcher = core.connect(&url).recv_blocking().unwrap().unwrap();
        run(&watcher, SCRIPT);
        eprintln!("--- PostgreSQL {}", watcher.server().version);
        Server {
            url,
            watcher,
            connection,
            core,
        }
    })
}

fn debugger(connection: &Connection) -> &'static dyn Debugger {
    connection.driver().debugger().unwrap()
}

impl Server {
    fn id(&self, name: &str) -> u32 {
        id(&self.watcher, name)
    }

    fn count(&self, sql: &str) -> i64 {
        let rows = fetch(&self.watcher, sql).unwrap();
        rows.iter().next().unwrap().parse(0).unwrap()
    }

    fn rivers(&self) -> i64 {
        self.count("select count(*) from otter_debug.river")
    }

    /// Runs `sql` in a transaction.
    fn call(&self, routine: &str, sql: &str) -> Debugged {
        let launch = Launch::Call {
            sql: sql.into(),
            in_transaction: true,
        };
        self.start(routine, launch, &[], true)
    }

    fn start(&self, routine: &str, launch: Launch, lines: &[usize], first: bool) -> Debugged {
        start(&self.connection, self.id(routine), launch, lines, first)
    }

    /// Waits until only the connection's own session is left, and makes sure
    /// that nothing stops any more.
    #[track_caller]
    fn assert_clean(&self, sessions: i64) {
        let left =
            format!("select count(*) from pg_stat_activity where application_name = '{NAME}'");
        let started = Instant::now();
        while self.count(&left) > sessions {
            if started.elapsed() > Duration::from_secs(8) {
                let rows = fetch(
                    &self.watcher,
                    "select pid, state, wait_event, query from pg_stat_activity \
                     where application_name <> ''",
                );
                panic!("sessions are left: {rows:?}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let locks = "select count(*) from pg_locks where relation = 'otter_debug.river'::regclass";
        assert_eq!(self.count(locks), 0);
        // A breakpoint would make another session wait for a debugger.
        let other = self
            .core
            .connect(&self.url)
            .recv_blocking()
            .unwrap()
            .unwrap();
        run(&other, "set statement_timeout = '3s'");
        run(&other, "select otter_debug.inner_f(1)");
        run(&other, "begin; select otter_debug.outer_f(1); rollback");
    }
}

fn id(session: &Session, name: &str) -> u32 {
    let sql = format!("select '{SCHEMA}.{name}'::regproc::oid");
    let rows = fetch(session, &sql).unwrap();
    rows.iter().next().unwrap().parse(0).unwrap()
}

fn start(
    connection: &Connection,
    routine: u32,
    launch: Launch,
    lines: &[usize],
    stop_at_first: bool,
) -> Debugged {
    let breakpoints = lines.iter().map(|&line| Breakpoint { routine, line });
    let plan = Plan {
        routine,
        launch,
        breakpoints: breakpoints.collect(),
        stop_at_first,
        page: 100,
    };
    begin(connection, plan)
}

fn begin(connection: &Connection, plan: Plan) -> Debugged {
    Debugged {
        debugging: Some(debugger(connection).start(connection, plan)),
        notices: Vec::new(),
        rows: Vec::new(),
        sources: Vec::new(),
        refused: Vec::new(),
    }
}

struct Debugged {
    debugging: Option<Debugging>,
    notices: Vec<String>,
    rows: Vec<Vec<Option<String>>>,
    sources: Vec<Source>,
    refused: Vec<String>,
}

impl Debugged {
    fn send(&self, command: Command) {
        self.debugging.as_ref().unwrap().send(command);
    }

    #[track_caller]
    fn next(&mut self) -> Event {
        let events = self.debugging.as_ref().unwrap().events();
        let started = Instant::now();
        loop {
            if let Ok(event) = events.try_recv() {
                return event;
            }
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "nothing happens"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The next event that isn't only for showing.
    #[track_caller]
    fn important(&mut self) -> Event {
        loop {
            match self.next() {
                Event::Running | Event::Reached(_) => {}
                Event::Source(source) => self.sources.push(source),
                Event::Refused(why) => self.refused.push(why),
                Event::Query(QueryEvent::Notice(notice)) => self.notices.push(notice.message),
                Event::Query(QueryEvent::Rows(batch)) => {
                    for row in 0..batch.rows() {
                        let cells = (0..batch.columns()).map(|ix| batch.cell(row, ix));
                        self.rows
                            .push(cells.map(|cell| cell.map(str::to_owned)).collect());
                    }
                }
                Event::Query(_) => {}
                event => return event,
            }
        }
    }

    #[track_caller]
    fn stop(&mut self) -> Stop {
        match self.important() {
            Event::Stopped(stop) => stop,
            event => panic!("no stop but {event:?}"),
        }
    }

    #[track_caller]
    fn after(&mut self, command: Command) -> Stop {
        self.send(command);
        self.stop()
    }

    #[track_caller]
    fn end(&mut self) -> CallEnd {
        match self.important() {
            Event::CallEnded(end) => end,
            event => panic!("no end but {event:?}"),
        }
    }

    #[track_caller]
    fn ended(&mut self) -> Option<String> {
        match self.important() {
            Event::Ended(why) => why,
            event => panic!("not ended but {event:?}"),
        }
    }

    #[track_caller]
    fn waiting(&mut self) {
        let event = self.important();
        assert!(matches!(event, Event::Waiting), "{event:?}");
    }
}

fn at(stop: &Stop) -> (usize, usize) {
    (stop.frames.len(), stop.frames[0].line)
}

fn variable<'a>(stop: &'a Stop, name: &str) -> &'a Variable {
    let found = stop.variables.iter().find(|variable| variable.name == name);
    found.unwrap_or_else(|| panic!("no {name} in {:?}", stop.variables))
}

fn value(stop: &Stop, name: &str) -> Option<String> {
    variable(stop, name).value.clone()
}

#[test]
fn steps_through_a_call() {
    let _one = one_at_a_time();
    for server in servers() {
        let mut call = server.call("outer_f", "select * from otter_debug.outer_f(2, 'otter')");
        let stop = call.stop();
        assert_eq!(at(&stop), (1, 5));
        assert_eq!(
            call.sources[0].lines,
            BTreeSet::from([5, 6, 7, 8, 10, 11, 12])
        );
        assert!(!stop.can_step_out);
        let a = variable(&stop, "a");
        assert_eq!(
            (a.type_name.as_str(), a.value.as_deref()),
            ("integer", Some("2"))
        );
        assert!(a.is_argument && variable(&stop, "total").is_argument);
        assert!(!variable(&stop, "i").is_argument);
        assert_eq!(value(&stop, "total"), None);

        let stop = call.after(Command::StepOver);
        assert_eq!(at(&stop), (1, 6));
        assert!(variable(&stop, "total").has_changed);
        assert!(!variable(&stop, "a").has_changed);
        // Looking again is no step.
        let stop = call.after(Command::SelectFrame(0));
        assert!(variable(&stop, "total").has_changed);
        assert_eq!(at(&call.after(Command::StepOver)), (1, 7));

        let stop = call.after(Command::StepInto);
        assert_eq!(at(&stop), (2, 6));
        assert!(stop.can_step_out);
        assert!(stop.frames[1].is_readable);
        assert_eq!(stop.frames[1].line, 7);
        assert_eq!(stop.frames[0].arguments, "n=1");
        assert_eq!(stop.unreadable, ["r"]);
        // Looking at the caller doesn't change where it goes on.
        let caller = call.after(Command::SelectFrame(1));
        assert_eq!(
            (caller.frame, value(&caller, "a").as_deref()),
            (1, Some("2"))
        );
        assert_eq!(at(&call.after(Command::StepOver)), (2, 7));

        let stop = call.after(Command::StepOut);
        assert_eq!(at(&stop), (1, 8));
        assert_eq!(value(&stop, "total").as_deref(), Some("2"));
        assert!(call.notices.is_empty());
        // Messages arrive when they are raised, not at the end.
        assert_eq!(at(&call.after(Command::StepOver)), (1, 7));
        assert_eq!(call.notices, ["round 1"]);
        assert_eq!(at(&call.after(Command::StepOver)), (1, 8));

        call.send(Command::Continue);
        let end = call.end();
        assert_eq!((&end.error, end.is_undecided), (&None, true));
        assert_eq!(call.rows, [[Some("done".to_owned()), Some("5".to_owned())]]);
        assert_eq!(server.rivers(), 0);
        call.send(Command::Undo);
        assert_eq!(call.ended(), None);
        assert_eq!(server.rivers(), 0);
        server.assert_clean(1);
    }
}

#[test]
fn stops_at_breakpoints_and_sets_values() {
    let _one = one_at_a_time();
    for server in servers() {
        let launch = Launch::Call {
            sql: "call otter_debug.outer_f(1)".replace("call", "select"),
            in_transaction: true,
        };
        let mut call = server.start("outer_f", launch, &[10], false);
        assert_eq!(at(&call.stop()), (1, 10));
        call.after(Command::SetValue {
            name: "a".into(),
            line: 0,
            value: Some("77".into()),
        });
        let stop = call.after(Command::SetValue {
            name: "b".into(),
            line: 0,
            value: Some("it's '1 + 1'".into()),
        });
        assert_eq!(value(&stop, "b").as_deref(), Some("it's '1 + 1'"));
        let stop = call.after(Command::SetValue {
            name: "a".into(),
            line: 0,
            value: Some("seven".into()),
        });
        assert_eq!(value(&stop, "a").as_deref(), Some("77"));
        assert_eq!(call.refused.len(), 1);
        let stop = call.after(Command::SetValue {
            name: "i".into(),
            line: 0,
            value: None,
        });
        assert_eq!(value(&stop, "i"), None);
        // One is added, and the one it stands at is taken away.
        let routine = server.id("outer_f");
        call.send(Command::SetBreakpoints(BTreeSet::from([Breakpoint {
            routine,
            line: 12,
        }])));
        assert_eq!(at(&call.after(Command::Continue)), (1, 12));
        call.send(Command::Continue);
        assert!(call.end().is_undecided);
        call.send(Command::Keep);
        assert_eq!(call.ended(), None);
        let kept = "select count(*) from otter_debug.river where id = 77 \
                    and name = upper('it''s ''1 + 1''')";
        assert_eq!(server.count(kept), 1);
        server.assert_clean(1);
    }
}

/// A breakpoint deep inside, reached without stepping: the caller must not be
/// read, as that crashes the server.
#[test]
fn never_reads_a_caller_it_did_not_stop_in() {
    let _one = one_at_a_time();
    for server in servers() {
        run(
            &server.watcher,
            "create function otter_debug.middle(n int) returns int language plpgsql as $$
declare t text := repeat('x', 100);
begin
  t := t || repeat('y', 10000);
  return otter_debug.inner_f(n) + length(t);
end $$",
        );
        let (outer, inner) = (server.id("middle"), server.id("inner_f"));
        let plan = Plan {
            routine: outer,
            launch: Launch::Call {
                sql: "select otter_debug.middle(n) from generate_series(1, 60) n".into(),
                in_transaction: true,
            },
            breakpoints: BTreeSet::from([Breakpoint {
                routine: inner,
                line: 6,
            }]),
            stop_at_first: false,
            page: 100,
        };
        let mut call = begin(&server.connection, plan);
        for round in 1..=60 {
            let stop = call.stop();
            assert_eq!(at(&stop), (2, 6), "round {round}");
            // Every call of the main routine is seen from its start.
            assert!(stop.frames[1].is_readable);
            let caller = call.after(Command::SelectFrame(1));
            assert_eq!(value(&caller, "n"), Some(round.to_string()));
            call.send(Command::Continue);
        }
        assert!(call.end().error.is_none());
        drop(call);
        // The same without the main routine: nothing is known of the caller.
        let mut call = server.start(
            "inner_f",
            Launch::Call {
                sql: "select otter_debug.middle(n) from generate_series(1, 3) n".into(),
                in_transaction: true,
            },
            &[],
            true,
        );
        let stop = call.stop();
        assert_eq!(at(&stop), (2, 6));
        assert!(!stop.frames[1].is_readable && !stop.can_step_out);
        assert_eq!(stop.frames[1].arguments, "n=1");
        call.send(Command::SelectFrame(1));
        assert_eq!(at(&call.after(Command::StepOver)), (2, 7));
        drop(call);
        server.assert_clean(1);
    }
}

#[test]
fn says_where_an_error_happened() {
    let _one = one_at_a_time();
    for server in servers() {
        let mut call = server.call("inner_f", "select otter_debug.inner_f(-4)");
        call.stop();
        call.send(Command::Continue);
        let end = call.end();
        let error = end.error.unwrap();
        assert!(error.message.contains("too cold: -4"), "{error}");
        let line = end.place.map(|place| place.line);
        assert_eq!((line, end.is_undecided), (Some(9), false));
        assert_eq!(call.ended(), None);

        // An argument that doesn't fit: the call never gets there.
        let mut call = server.call("inner_f", "select otter_debug.inner_f('x')");
        let end = call.end();
        assert!(end.error.is_some() && !end.has_stopped);
        assert_eq!(call.ended(), None);
        server.assert_clean(1);
    }
}

#[test]
fn a_procedure_can_commit_by_itself() {
    let _one = one_at_a_time();
    for server in servers() {
        let sql = "call otter_debug.commits()";
        let mut call = server.call("commits", sql);
        call.stop();
        call.send(Command::Continue);
        assert!(call.end().error.is_some());
        call.ended();
        assert_eq!(server.rivers(), 0);
        let launch = Launch::Call {
            sql: sql.into(),
            in_transaction: false,
        };
        let mut call = server.start("commits", launch, &[], true);
        assert_eq!(at(&call.stop()), (1, 3));
        call.after(Command::StepOver);
        assert_eq!(at(&call.after(Command::StepOver)), (1, 5));
        assert_eq!(server.rivers(), 1);
        call.send(Command::Continue);
        let end = call.end();
        assert_eq!((end.error, end.is_undecided), (None, false));
        assert_eq!(call.ended(), None);
        assert_eq!(server.rivers(), 2);
        server.assert_clean(1);
    }
}

#[test]
fn waits_for_calls_of_others() {
    let _one = one_at_a_time();
    for server in servers() {
        let mut wait = server.start("on_change", Launch::Wait, &[], true);
        wait.waiting();
        let other = server
            .core
            .connect(&server.url)
            .recv_blocking()
            .unwrap()
            .unwrap();
        // Longer than any timer of the wait.
        std::thread::sleep(Duration::from_secs(6));
        for id in 11..=12 {
            let sql = format!("insert into otter_debug.river values ({id}, 'elbe')");
            let query = other.execute(&sql, 10);
            let Event::Attached(caller) = wait.important() else {
                panic!("nobody came");
            };
            assert!(caller.statement.contains("elbe"), "{caller:?}");
            let stop = wait.stop();
            assert_eq!(at(&stop), (1, 3));
            assert!(stop.unreadable.contains(&"new".to_owned()));
            assert_eq!(at(&wait.after(Command::StepOver)), (1, 4));
            wait.send(Command::Continue);
            let end = wait.end();
            assert_eq!((end.error, end.is_undecided), (None, false));
            wait.waiting();
            let last = common::events(&query).pop();
            assert!(
                matches!(last, Some(QueryEvent::Finished { .. })),
                "{last:?}"
            );
        }
        // Letting go while it waits at a stop, after a sleep that leaves an
        // interrupted wait behind in the other session.
        let mut wait = {
            drop(wait);
            server.start("sleeps", Launch::Wait, &[], true)
        };
        wait.waiting();
        run(&other, "set client_connection_check_interval = '20ms'");
        let query = other.execute("select otter_debug.sleeps(0.2)", 10);
        assert!(matches!(wait.important(), Event::Attached(_)));
        wait.stop();
        wait.after(Command::StepOver);
        wait.debugging.as_ref().unwrap().stop();
        assert_eq!(wait.ended(), None);
        let last = common::events(&query).pop();
        assert!(
            matches!(last, Some(QueryEvent::Finished { .. })),
            "{last:?}"
        );
        assert_eq!(server.rivers(), 2);
        server.assert_clean(1);
    }
}

/// Other settings of the server interrupt the wait for the target.
#[test]
fn survives_a_reload_and_time_limits() {
    let _one = one_at_a_time();
    for server in servers() {
        run(
            &server.watcher,
            "alter database postgres set client_connection_check_interval = '100ms'; \
             alter database postgres set statement_timeout = '700ms'; \
             alter database postgres set idle_in_transaction_session_timeout = '700ms'",
        );
        let (_core, connection) = open(&server.url);
        let mut call = {
            let launch = Launch::Call {
                sql: "select otter_debug.sleeps(1.5)".into(),
                in_transaction: true,
            };
            start(&connection, server.id("sleeps"), launch, &[], true)
        };
        call.stop();
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(at(&call.after(Command::StepOver)), (1, 4));
        call.send(Command::StepOver);
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(300));
            run(&server.watcher, "select pg_reload_conf()");
        }
        assert_eq!(at(&call.stop()), (1, 5));
        // Everything still answers the right question.
        assert_eq!(
            value(&call.after(Command::SelectFrame(0)), "s").as_deref(),
            Some("1.5")
        );
        call.send(Command::Continue);
        assert!(call.end().is_undecided);
        std::thread::sleep(Duration::from_secs(1));
        call.send(Command::Keep);
        assert_eq!(call.ended(), None);
        run(&server.watcher, "alter database postgres reset all");
        drop(connection);
        server.assert_clean(1);
    }
}

#[test]
fn stopping_leaves_nothing_behind() {
    let _one = one_at_a_time();
    for server in servers() {
        // At a stop, with a change that has to be undone.
        let launch = |sql: &str| Launch::Call {
            sql: sql.into(),
            in_transaction: true,
        };
        let sql = "select otter_debug.outer_f(1)";
        let mut call = server.start("outer_f", launch(sql), &[12], false);
        call.stop();
        call.debugging.as_ref().unwrap().stop();
        assert_eq!(call.ended(), None);
        server.assert_clean(1);

        // By closing it, at the question at the end.
        let mut call = server.start("outer_f", launch(sql), &[], true);
        call.stop();
        call.send(Command::Continue);
        assert!(call.end().is_undecided);
        drop(call);
        server.assert_clean(1);

        // While a statement runs.
        let sql = "select otter_debug.sleeps(60)";
        let mut call = server.start("sleeps", launch(sql), &[], true);
        call.stop();
        call.after(Command::StepOver);
        call.send(Command::StepOver);
        std::thread::sleep(Duration::from_millis(500));
        drop(call);
        server.assert_clean(1);

        // While it waits for a call, and with the whole program ending.
        let mut wait = server.start("outer_f", Launch::Wait, &[], true);
        wait.waiting();
        let mut call = server.start(
            "inner_f",
            launch("select otter_debug.inner_f(1)"),
            &[],
            true,
        );
        call.stop();
        assert!(stop_all(Duration::from_secs(5)));
        server.assert_clean(1);
        assert_eq!(server.rivers(), 0);
    }
}

/// Runs in a process of its own, until that is killed.
#[test]
fn crash_child() {
    let Ok(wish) = std::env::var("OTTER_DEBUG_CHILD") else {
        return;
    };
    let (url, state) = wish.split_once(' ').unwrap();
    let (_core, connection) = open(url);
    let id = |name| id(connection.metadata(), name);
    let launch = |sql: &str| Launch::Call {
        sql: sql.into(),
        in_transaction: true,
    };
    let sleeps = "select otter_debug.sleeps(600)";
    let _call = match state {
        "paused" => {
            let sql = "select otter_debug.outer_f(1)";
            let mut call = start(&connection, id("outer_f"), launch(sql), &[12], false);
            call.stop();
            call
        }
        "paused after a sleep" => {
            let mut call = start(&connection, id("sleeps"), launch(sleeps), &[], true);
            call.stop();
            call.after(Command::StepOver);
            call
        }
        "running" => {
            let mut call = start(&connection, id("sleeps"), launch(sleeps), &[], true);
            call.stop();
            call.after(Command::StepOver);
            call.send(Command::StepOver);
            call
        }
        "waiting" => {
            let mut call = start(&connection, id("outer_f"), Launch::Wait, &[], true);
            call.waiting();
            call
        }
        "holding another" => {
            let mut call = start(&connection, id("on_change"), Launch::Wait, &[], true);
            call.waiting();
            println!("\nWAITING");
            assert!(matches!(call.important(), Event::Attached(_)));
            call.stop();
            call
        }
        "undecided" => {
            let sql = "select otter_debug.outer_f(1)";
            let mut call = start(&connection, id("outer_f"), launch(sql), &[], true);
            call.stop();
            call.send(Command::Continue);
            call.end();
            call
        }
        _ => panic!("{state}?"),
    };
    println!("\nREADY");
    std::thread::sleep(Duration::from_secs(600));
}

#[test]
fn a_crash_leaves_nothing_behind() {
    let _one = one_at_a_time();
    for server in servers() {
        for state in [
            "paused",
            "paused after a sleep",
            "running",
            "waiting",
            "undecided",
            "holding another",
        ] {
            let mut child = Program::new(std::env::current_exe().unwrap())
                .args(["--exact", "crash_child", "--nocapture"])
                .env("OTTER_DEBUG_CHILD", format!("{} {state}", server.url))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut lines = lines.map_while(Result::ok);
            let other = server.core.connect(&server.url).recv_blocking();
            let other = other.unwrap().unwrap();
            let held = (state == "holding another").then(|| {
                assert!(lines.any(|line| line == "WAITING"));
                other.execute("insert into otter_debug.river values (7, 'ilz')", 10)
            });
            assert!(lines.any(|line| line == "READY"), "{state}");
            // Longer than any timer of the sessions.
            std::thread::sleep(Duration::from_secs(6));
            // Kills it without any chance to clean up.
            child.kill().unwrap();
            child.wait().unwrap();
            eprintln!("killed while {state}");
            if let Some(held) = held {
                // The other session goes on as if nothing had been.
                let last = common::events(&held).pop();
                assert!(
                    matches!(last, Some(QueryEvent::Finished { .. })),
                    "{last:?}"
                );
            }
            server.assert_clean(1);
        }
        assert_eq!(server.rivers(), 1);
    }
}

#[test]
fn says_what_is_missing() {
    let _one = one_at_a_time();
    for server in servers() {
        let readiness =
            |session: &Session| block_on(debugger(&server.connection).readiness(session)).unwrap();
        let ready = readiness(&server.watcher);
        assert!(ready.is_ready(), "{ready:?}");
        run(
            &server.watcher,
            "drop database if exists otter_debug_empty; create database otter_debug_empty; \
             drop role if exists otter_debug_user; create role otter_debug_user login",
        );
        let (host, _) = server.url.rsplit_once('/').unwrap();
        let url = format!("{host}/otter_debug_empty");
        let connect = |url: &str| server.core.connect(url).recv_blocking().unwrap().unwrap();
        let session = connect(&url);
        let empty = readiness(&session);
        assert!(empty.available && !empty.installed && !empty.is_ready());
        assert_eq!(empty.preloaded, Some(true));
        run(&session, &empty.install);
        assert!(readiness(&session).is_ready());
        drop(session);
        let session = connect(&server.url.replace("postgres@", "otter_debug_user@"));
        let user = readiness(&session);
        assert!(!user.allowed && user.preloaded.is_none() && !user.is_ready());
        drop(session);
        run(
            &server.watcher,
            "drop database otter_debug_empty with (force); drop role otter_debug_user",
        );
    }
}

/// The extension only has room for 50 sessions, and never frees any of them
/// by itself.
#[test]
fn gives_its_place_back() {
    let _one = one_at_a_time();
    let Some(server) = servers().last() else {
        return;
    };
    for round in 1..=60 {
        let mut debugged = server.call("inner_f", "select otter_debug.inner_f(1)");
        let started = Instant::now();
        debugged.stop();
        if round == 1 {
            eprintln!("the first stop took {:?}", started.elapsed());
        }
        debugged.debugging.as_ref().unwrap().stop();
        debugged.ended();
    }
    server.assert_clean(1);
}

/// A stopped session only notices that it was ended when it goes on.
#[test]
fn says_that_the_call_was_ended() {
    let _one = one_at_a_time();
    for server in servers() {
        let mut debugged = server.call("inner_f", "select otter_debug.inner_f(1)");
        debugged.stop();
        run(
            &server.watcher,
            "select pg_terminate_backend(pid) from pg_stat_activity \
             where application_name = 'otter-debugged' and query like '%inner_f(1)%'",
        );
        debugged.send(Command::Continue);
        assert!(debugged.ended().is_some());
        server.assert_clean(1);
    }
}

/// Creating a database interrupts every session of the server, and with that
/// the extension.
#[test]
fn ends_in_order_when_it_is_interrupted() {
    let _one = one_at_a_time();
    for server in servers() {
        let mut call = server.call("outer_f", "select otter_debug.outer_f(1000)");
        call.stop();
        let (noise, is_over) = std::sync::mpsc::channel::<()>();
        let watcher = &server.watcher;
        let why = std::thread::scope(|scope| {
            scope.spawn(move || {
                while is_over.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
                    run(watcher, "create database otter_debug_noise");
                    run(watcher, "drop database otter_debug_noise");
                }
            });
            // Ends the noise, also if this panics.
            let _noise = noise;
            (0..300).find_map(|_| {
                call.send(Command::StepOver);
                match call.important() {
                    Event::Stopped(_) => None,
                    Event::Ended(why) => Some(why),
                    event => panic!("{event:?}"),
                }
            })
        });
        // None at all would be better still.
        if let Some(why) = why {
            assert!(why.unwrap().contains("was interrupted"));
        }
        drop(call);
        server.assert_clean(1);
        assert_eq!(server.rivers(), 0);
    }
}

#[test]
fn a_read_only_connection_stays_that() {
    let _one = one_at_a_time();
    for server in servers() {
        let (_core, connection) = open_url(&server.url, |profile| {
            profile.params.read_only = true;
        });
        let launch = |sql: &str, in_transaction| Launch::Call {
            sql: sql.into(),
            in_transaction,
        };
        // Reading can be debugged as anywhere. The server refuses the rest.
        let sql = "select otter_debug.outer_f(1)";
        let mut call = start(
            &connection,
            server.id("outer_f"),
            launch(sql, true),
            &[],
            true,
        );
        call.stop();
        call.send(Command::Continue);
        let error = call.end().error.expect("it wrote");
        assert_eq!(error.code.as_deref(), Some("25006"), "{error:?}");
        call.ended();
        // This isn't even sent.
        let sql = "call otter_debug.commits()";
        let mut call = start(
            &connection,
            server.id("commits"),
            launch(sql, false),
            &[],
            true,
        );
        let error = call.end().error.expect("it was sent");
        assert!(error.message.contains("read-only"), "{error:?}");
        call.ended();
        assert_eq!(server.rivers(), 0);
    }
}

/// These servers are newer than the others here: they note a number of their
/// own among the options of each column.
#[test]
fn numbers_of_the_server_are_not_options() {
    let _guard = one_at_a_time();
    for url in urls() {
        let (_core, connection) = open(&url);
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        run(
            &session,
            "drop schema if exists otter_options cascade;
             create schema otter_options;
             create table otter_options.river (id int, name text);
             alter table otter_options.river alter name set (n_distinct = 5);",
        );
        let catalog = catalogs::read(&connection, Introspect::schema("otter_options"));
        let table = catalog
            .schema("otter_options")
            .unwrap()
            .relation("river")
            .unwrap();
        let options = table.columns.iter().map(|column| &column.options);
        assert_eq!(
            options.collect::<Vec<_>>(),
            [&vec![], &vec!["n_distinct=5".to_owned()]]
        );
        run(&session, "drop schema otter_options cascade");
    }
}
