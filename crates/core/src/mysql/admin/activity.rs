use std::collections::HashMap;

use super::{if_allowed, is_maria, number};
use crate::{
    QueryError, Rows, Session,
    admin::{Activity, ServerSession, SessionState, WantedLock},
};

/// Transactions, which only those with `PROCESS` may see.
const TRANSACTIONS: &str = "
select trx_mysql_thread_id, timestampdiff(microsecond, trx_started, now(6)) / 1000000,
    trx_state, timestampdiff(microsecond, trx_wait_started, now(6)) / 1000000
from information_schema.innodb_trx where trx_mysql_thread_id > 0";

/// The name that a program gave when it connected.
const PROGRAMS: &str = "
select processlist_id, max(attr_value) from performance_schema.session_connect_attrs
where attr_name = 'program_name' group by processlist_id";

/// What sessions did last. Only MySQL writes this down by default.
const LAST: &str = "
select t.processlist_id, s.sql_text from performance_schema.events_statements_current s
join performance_schema.threads t on t.thread_id = s.thread_id
where t.processlist_command = 'Sleep' and s.sql_text is not null and s.nesting_event_id is null";

/// Rows that somebody waits for.
const ROW_WAITS: &str = "
select r.processlist_id, b.processlist_id, l.object_schema, l.object_name, l.index_name,
    l.lock_mode, l.lock_type
from performance_schema.data_lock_waits w
join performance_schema.data_locks l on l.engine_lock_id = w.requesting_engine_lock_id
join performance_schema.threads r on r.thread_id = w.requesting_thread_id
join performance_schema.threads b on b.thread_id = w.blocking_thread_id";

const ROW_WAITS_MARIADB: &str = "
select r.trx_mysql_thread_id, b.trx_mysql_thread_id, l.lock_table, '', l.lock_index,
    l.lock_mode, l.lock_type
from information_schema.innodb_lock_waits w
join information_schema.innodb_trx r on r.trx_id = w.requesting_trx_id
join information_schema.innodb_trx b on b.trx_id = w.blocking_trx_id
join information_schema.innodb_locks l on l.lock_id = w.requested_lock_id";

/// Who has whole tables and other objects, where somebody waits for one.
const OBJECT_LOCKS: &str = "
select t.processlist_id, l.object_type, coalesce(l.object_schema, ''),
    coalesce(l.object_name, ''), l.lock_type, l.lock_status = 'PENDING'
from performance_schema.metadata_locks l
join performance_schema.threads t on t.thread_id = l.owner_thread_id
where t.processlist_id is not null
    and exists (select 1 from performance_schema.metadata_locks p
        where p.lock_status = 'PENDING' and p.object_type = l.object_type
            and p.object_schema <=> l.object_schema and p.object_name <=> l.object_name)";

const RECORDS_OBJECT_LOCKS: &str = "
select count(*) from performance_schema.setup_instruments
where name = 'wait/lock/metadata/sql/mdl' and enabled = 'YES'";

const TURN_ON_OBJECT_LOCKS: &str = "UPDATE performance_schema.setup_instruments SET enabled = \
     'YES', timed = 'YES' WHERE name = 'wait/lock/metadata/sql/mdl'";

struct Transaction {
    age: Option<f64>,
    is_waiting: bool,
    waiting: Option<f64>,
}

/// How often to read it all until its parts belong together.
const MAX_ATTEMPTS: u32 = 3;

pub async fn read(session: &Session) -> Result<Activity, QueryError> {
    let mut attempt = 1;
    loop {
        let activity = read_once(session).await?;
        // The list comes first, so a session can start to wait after that.
        let fits = |session: &ServerSession| {
            session.blocked_by.is_empty() || session.state == SessionState::Active
        };
        if attempt == MAX_ATTEMPTS || activity.sessions.iter().all(fits) {
            return Ok(activity);
        }
        attempt += 1;
    }
}

async fn read_once(session: &Session) -> Result<Activity, QueryError> {
    let is_maria = is_maria(session.server());
    let time = match is_maria {
        true => "time_ms / 1000",
        false => "time",
    };
    let rows = session
        .fetch(&format!(
            "select id, user, host, db, command, {time}, state, info, id = connection_id() \
             from information_schema.processlist order by id"
        ))
        .await?;
    let transactions = if_allowed(session, TRANSACTIONS).await?;
    let is_hidden = transactions.is_none();
    let transactions: HashMap<i64, Transaction> = transactions
        .unwrap_or_default()
        .iter()
        .map(|row| {
            let transaction = Transaction {
                age: row.parse(1),
                is_waiting: row.text(2) == "LOCK WAIT",
                waiting: row.parse(3),
            };
            (row.parse(0).unwrap_or_default(), transaction)
        })
        .collect();
    // Nice to have, so nothing is said if they can't be read.
    let texts = async |sql: &str| -> HashMap<i64, String> {
        let rows = session.fetch(sql).await.unwrap_or_default();
        let texts = rows.iter();
        texts
            .map(|row| (row.parse(0).unwrap_or_default(), row.text(1).to_owned()))
            .collect()
    };
    let programs = texts(PROGRAMS).await;
    let last = texts(LAST).await;
    let mut sessions: Vec<_> = rows
        .iter()
        .map(|row| {
            let id = row.parse(0).unwrap_or_default();
            let transaction = transactions.get(&id);
            let command = row.text(4);
            let user = row.text(1);
            let is_client = !matches!(
                command,
                "Daemon"
                    | "Binlog Dump"
                    | "Binlog Dump GTID"
                    | "Connect"
                    | "Slave_IO"
                    | "Slave_SQL"
                    | "Slave_worker"
            ) && !matches!(user, "system user" | "event_scheduler");
            let is_idle = command == "Sleep";
            let state = match (is_idle, transaction) {
                (true, Some(_)) => SessionState::IdleInTransaction,
                (true, None) => SessionState::Idle,
                _ => SessionState::Active,
            };
            let seconds = row.parse::<f64>(5).map(|seconds| seconds.max(0.));
            let statement = row.string(7).or_else(|| last.get(&id).cloned());
            ServerSession {
                id,
                user: user.to_owned(),
                database: row.text(3).to_owned(),
                application: programs.get(&id).cloned().unwrap_or_default(),
                client: client(row.text(2)),
                kind: match is_client {
                    true => "client".into(),
                    false => format!("{user} {}", command.to_lowercase()),
                },
                is_client,
                is_own: row.bool(8),
                state,
                statement: statement.filter(|sql| !sql.is_empty()),
                wait: row
                    .string(6)
                    .filter(|state| !is_idle && says_something(state)),
                statement_age: seconds.filter(|_| !is_idle),
                transaction_age: transaction.and_then(|transaction| transaction.age),
                state_age: seconds,
                ..ServerSession::default()
            }
        })
        .collect();
    let mut hidden = is_hidden.then(|| {
        "You only see your own sessions, and not who waits for whom. To see all, ask an \
         administrator for: GRANT PROCESS ON *.* TO your user."
            .to_owned()
    });
    let waits_for_row = |id: i64| transactions.get(&id).is_some_and(|it| it.is_waiting);
    let waits_for_object = |session: &ServerSession| {
        let state = session.wait.as_deref().unwrap_or_default();
        state.starts_with("Waiting for") && state.ends_with("lock")
    };
    if sessions.iter().any(|session| waits_for_row(session.id)) {
        let sql = match is_maria {
            true => ROW_WAITS_MARIADB,
            false => ROW_WAITS,
        };
        let waits = if_allowed(session, sql).await?;
        let can_read = waits.is_some();
        let mut is_known = false;
        for row in waits.unwrap_or_default().iter() {
            let (Some(waiter), Some(blocker)) = (row.parse::<i64>(0), row.parse::<i64>(1)) else {
                continue;
            };
            let Some(waiter) = sessions.iter_mut().find(|session| session.id == waiter) else {
                continue;
            };
            is_known = true;
            if !waiter.blocked_by.contains(&blocker) {
                waiter.blocked_by.push(blocker);
            }
            let table = match row.text(3) {
                "" => row.text(2).replace('`', ""),
                name => format!("{}.{name}", row.text(2)),
            };
            waiter.wanted = Some(WantedLock {
                mode: row_mode(row.text(5)),
                object: match row.text(6) {
                    "RECORD" => format!("a row of {table}"),
                    _ => table,
                },
                waiting: transactions.get(&waiter.id).and_then(|it| it.waiting),
            });
        }
        if !is_known {
            let is_off = number(session, "select @@performance_schema").await? == 0.;
            hidden = Some(
                match (can_read, is_off) {
                    (false, _) => {
                        "Somebody waits for a lock, but you may not see who has it. Ask an \
                         administrator for: GRANT SELECT ON performance_schema.* TO your user."
                    }
                    (true, true) => {
                        "Somebody waits for a lock, but this server doesn't tell who has it, \
                         because performance_schema is off. To change that, write \
                         performance_schema = ON below [mysqld] in its configuration and restart \
                         it."
                    }
                    // It is over by now.
                    (true, false) => "",
                }
                .to_owned(),
            )
            .filter(|text| !text.is_empty())
            .or(hidden);
        }
    }
    if sessions.iter().any(waits_for_object) {
        match object_locks(session).await? {
            Ok(locks) => {
                for session in sessions
                    .iter_mut()
                    .filter(|session| waits_for_object(session))
                {
                    let Some(wanted) = locks
                        .iter()
                        .find(|lock| lock.is_pending && lock.session == session.id)
                    else {
                        continue;
                    };
                    for blocker in blockers(wanted, &locks) {
                        if !session.blocked_by.contains(&blocker) {
                            session.blocked_by.push(blocker);
                        }
                    }
                    session.wanted = Some(WantedLock {
                        mode: wanted.mode.to_lowercase().replace('_', " "),
                        object: wanted.title(),
                        waiting: session.statement_age,
                    });
                }
            }
            Err(reason) => hidden = hidden.or(Some(reason)),
        }
    }
    Ok(Activity {
        sessions,
        // Every reason above also says who waits for whom isn't known.
        hides_locks: hidden.is_some(),
        hidden,
    })
}

/// The host without the port, which changes every time.
fn client(host: &str) -> String {
    match host.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => host.to_owned(),
        _ => host.to_owned(),
    }
}

/// Most states only say that it works on the statement.
fn says_something(state: &str) -> bool {
    state.starts_with("Waiting") || state.starts_with("User") || state.contains("lock")
}

/// `X,REC_NOT_GAP` says more than most want to know.
fn row_mode(mode: &str) -> String {
    let (kind, rest) = mode.split_once(',').unwrap_or((mode, ""));
    let kind = match kind {
        "S" => "shared lock",
        "X" => "exclusive lock",
        "IS" => "shared intention lock",
        "IX" => "exclusive intention lock",
        "AUTO_INC" | "AUTO-INC" => "lock for the next number",
        other => return other.to_owned(),
    };
    match rest.contains("INSERT_INTENTION") {
        true => format!("{kind} for inserting"),
        false => kind.to_owned(),
    }
}

#[derive(Debug, Clone)]
struct ObjectLock {
    session: i64,
    kind: String,
    schema: String,
    name: String,
    mode: String,
    is_pending: bool,
}

impl ObjectLock {
    fn is_on_same(&self, other: &Self) -> bool {
        (&self.kind, &self.schema, &self.name) == (&other.kind, &other.schema, &other.name)
    }

    fn title(&self) -> String {
        let kind = self.kind.to_lowercase().replace('_', " ");
        match (self.kind.as_str(), self.name.is_empty()) {
            ("TABLE", false) => format!("{}.{}", self.schema, self.name),
            (_, false) if self.schema.is_empty() => format!("{kind} {}", self.name),
            (_, false) => format!("{kind} {}.{}", self.schema, self.name),
            (_, true) if self.schema.is_empty() => match kind.as_str() {
                "global" | "backup" | "commit" => "the whole server".into(),
                _ => kind,
            },
            (_, true) => format!("{kind} {}", self.schema),
        }
    }
}

/// The locks, or why they aren't known.
async fn object_locks(session: &Session) -> Result<Result<Vec<ObjectLock>, String>, QueryError> {
    if number(session, "select @@performance_schema").await? == 0. {
        return Ok(Err(
            "Somebody waits for a table, but this server doesn't tell who has it, because \
             performance_schema is off. To change that, write performance_schema = ON below \
             [mysqld] in its configuration and restart it."
                .into(),
        ));
    }
    let may_not = "Somebody waits for a table, but you may not see who has it. Ask an \
                   administrator for: GRANT SELECT ON performance_schema.* TO your user.";
    let Some(rows) = if_allowed(session, OBJECT_LOCKS).await? else {
        return Ok(Err(may_not.into()));
    };
    let locks: Vec<_> = rows
        .iter()
        .map(|row| ObjectLock {
            session: row.parse(0).unwrap_or_default(),
            kind: row.text(1).to_owned(),
            schema: row.text(2).to_owned(),
            name: row.text(3).to_owned(),
            mode: row.text(4).to_owned(),
            is_pending: row.bool(5),
        })
        .collect();
    if locks.is_empty() && number(session, RECORDS_OBJECT_LOCKS).await.unwrap_or(1.) == 0. {
        return Ok(Err(format!(
            "Somebody waits for a table, but this server doesn't write down who has it. From \
             now on it does after: {TURN_ON_OBJECT_LOCKS}"
        )));
    }
    Ok(Ok(locks))
}

/// Who has to finish before a wish comes true: those with a lock that doesn't
/// go with it, or else those further ahead in the queue.
fn blockers(wanted: &ObjectLock, all: &[ObjectLock]) -> Vec<i64> {
    let others = |is_pending: bool| -> Vec<i64> {
        let others = all.iter().filter(|other| {
            other.is_pending == is_pending
                && other.session != wanted.session
                && other.is_on_same(wanted)
                && excludes(&wanted.mode, &other.mode)
        });
        others.map(|other| other.session).collect()
    };
    let owners = others(false);
    match owners.is_empty() {
        true => others(true),
        false => owners,
    }
}

/// Whether two sessions can't have these locks on one object at a time, as in
/// `sql/mdl.cc` of both servers.
fn excludes(a: &str, b: &str) -> bool {
    /// From weak to strong, each with those that it doesn't go with.
    const TABLE: [(&str, &[&str]); 9] = [
        ("SHARED", &[]),
        ("SHARED_HIGH_PRIO", &[]),
        ("SHARED_READ", &["SHARED_NO_READ_WRITE"]),
        (
            "SHARED_WRITE",
            &[
                "SHARED_READ_ONLY",
                "SHARED_NO_WRITE",
                "SHARED_NO_READ_WRITE",
            ],
        ),
        (
            "SHARED_WRITE_LOW_PRIO",
            &[
                "SHARED_READ_ONLY",
                "SHARED_NO_WRITE",
                "SHARED_NO_READ_WRITE",
            ],
        ),
        (
            "SHARED_UPGRADABLE",
            &[
                "SHARED_UPGRADABLE",
                "SHARED_NO_WRITE",
                "SHARED_NO_READ_WRITE",
            ],
        ),
        (
            "SHARED_READ_ONLY",
            &[
                "SHARED_WRITE",
                "SHARED_WRITE_LOW_PRIO",
                "SHARED_NO_READ_WRITE",
            ],
        ),
        (
            "SHARED_NO_WRITE",
            &[
                "SHARED_WRITE",
                "SHARED_WRITE_LOW_PRIO",
                "SHARED_UPGRADABLE",
                "SHARED_NO_WRITE",
                "SHARED_NO_READ_WRITE",
            ],
        ),
        (
            "SHARED_NO_READ_WRITE",
            &[
                "SHARED_READ",
                "SHARED_WRITE",
                "SHARED_WRITE_LOW_PRIO",
                "SHARED_UPGRADABLE",
                "SHARED_READ_ONLY",
                "SHARED_NO_WRITE",
                "SHARED_NO_READ_WRITE",
            ],
        ),
    ];
    if a == "EXCLUSIVE" || b == "EXCLUSIVE" {
        return true;
    }
    if a == "INTENTION_EXCLUSIVE" || b == "INTENTION_EXCLUSIVE" {
        return a != b;
    }
    let known = TABLE.iter().find(|(mode, _)| *mode == a);
    known.is_none_or(|(_, others)| others.contains(&b))
}

pub fn signalled(answer: Result<Rows, QueryError>) -> Result<Option<bool>, QueryError> {
    match answer {
        Ok(_) => Ok(Some(true)),
        Err(error) => match error.code.as_deref() {
            // There is no such session.
            Some("1094") => Ok(None),
            Some("1095") => Err(QueryError::new(
                "This session belongs to somebody else. To end it, ask an administrator for: \
                 GRANT CONNECTION_ADMIN ON *.* TO your user (CONNECTION ADMIN on MariaDB).",
            )),
            _ => Err(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(session: i64, mode: &str, is_pending: bool) -> ObjectLock {
        ObjectLock {
            session,
            kind: "TABLE".into(),
            schema: "shop".into(),
            name: "orders".into(),
            mode: mode.into(),
            is_pending,
        }
    }

    #[test]
    fn a_queue_behind_a_table() {
        // Two read, one wants to change the table, and one wants to read.
        let locks = [
            lock(1, "SHARED_READ", false),
            lock(2, "SHARED_READ", false),
            lock(3, "SHARED_UPGRADABLE", false),
            lock(3, "EXCLUSIVE", true),
            lock(4, "SHARED_READ", true),
        ];
        assert_eq!(blockers(&locks[3], &locks), [1, 2]);
        // It could go on with those that read, so only the queue is in its way.
        assert_eq!(blockers(&locks[4], &locks), [3]);
        assert_eq!(locks[0].title(), "shop.orders");
    }

    #[test]
    fn exclusion_goes_both_ways() {
        let modes = [
            "SHARED",
            "SHARED_HIGH_PRIO",
            "SHARED_READ",
            "SHARED_WRITE",
            "SHARED_WRITE_LOW_PRIO",
            "SHARED_UPGRADABLE",
            "SHARED_READ_ONLY",
            "SHARED_NO_WRITE",
            "SHARED_NO_READ_WRITE",
            "EXCLUSIVE",
        ];
        for a in modes {
            for b in modes {
                assert_eq!(excludes(a, b), excludes(b, a), "{a} and {b}");
            }
        }
        assert!(!excludes("INTENTION_EXCLUSIVE", "INTENTION_EXCLUSIVE"));
        assert!(excludes("INTENTION_EXCLUSIVE", "SHARED"));
    }

    #[test]
    fn hosts_lose_their_port() {
        assert_eq!(client("172.17.0.1:43210"), "172.17.0.1");
        assert_eq!(client("localhost"), "localhost");
        assert_eq!(client(""), "");
    }
}
