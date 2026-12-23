use super::literal;
use crate::{
    QueryError, Session,
    admin::{Activity, ServerSession, SessionState, WantedLock},
};

/// Asking who blocks a session briefly stops all locking, so it is only done
/// for those that wait.
const ACTIVITY: &str = "
select a.pid, a.backend_start, a.usename, a.datname, a.application_name,
    coalesce(a.client_hostname, host(a.client_addr)), a.backend_type, a.state, a.query,
    a.wait_event_type, a.wait_event, a.pid = pg_backend_pid(),
    extract(epoch from now.at - a.backend_start), extract(epoch from now.at - a.query_start),
    extract(epoch from now.at - a.xact_start), extract(epoch from now.at - a.state_change),
    case when a.wait_event_type = 'Lock'
        then array_to_string(pg_blocking_pids(a.pid), ',') end,
    l.mode, l.locktype, l.object, extract(epoch from now.at - l.waitstart),
    a.leader_pid
from (select clock_timestamp() as at) now, pg_stat_activity a
left join lateral (
    select l.mode, l.locktype, l.waitstart,
        case when l.relation is not null then coalesce(
            (select format('%s.%s', n.nspname, c.relname) from pg_class c
             join pg_namespace n on n.oid = c.relnamespace
             where c.oid = l.relation
                 and l.database in (0, (select oid from pg_database
                                        where datname = current_database()))),
            'a table of another database') end as object
    from pg_locks l where l.pid = a.pid and not l.granted
    limit 1
) l on a.wait_event_type = 'Lock'
order by a.backend_start, a.pid";

const PREPARED: &str = "
select p.gid, p.owner, p.database, extract(epoch from clock_timestamp() - p.prepared)
from pg_prepared_xacts p order by p.prepared";

const HIDDEN: &str = "<insufficient privilege>";

/// What the server writes for a prepared transaction that blocks somebody.
const NOBODY: i64 = 0;

pub async fn read(session: &Session) -> Result<Activity, QueryError> {
    let rows = session.fetch(ACTIVITY).await?;
    let mut activity = Activity::default();
    let mut is_hidden = false;
    for row in rows.iter() {
        let seconds = |column| row.parse::<f64>(column).map(|seconds: f64| seconds.max(0.));
        let statement = row.string(8).filter(|sql| sql != HIDDEN);
        is_hidden |= row.get(8) == Some(HIDDEN);
        let wait = match (row.get(9), row.get(10)) {
            // This only says that it waits for its next statement.
            (Some("Client"), Some("ClientRead")) | (None, _) => None,
            (Some("Activity"), _) => None,
            (Some(kind), event) => Some(format!("{kind}: {}", event.unwrap_or_default())),
        };
        let blocked_by = row.text(16).split(',').filter_map(|pid| pid.parse().ok());
        let wanted = row.string(17).map(|mode| WantedLock {
            mode,
            object: locked_object(row.text(18), row.get(19)),
            waiting: seconds(20),
        });
        let kind = row.text(6).to_owned();
        activity.sessions.push(ServerSession {
            id: row.parse(0).unwrap_or_default(),
            started: row.text(1).to_owned(),
            user: row.text(2).to_owned(),
            database: row.text(3).to_owned(),
            application: row.text(4).to_owned(),
            client: row.text(5).to_owned(),
            is_client: kind == "client backend" || (kind.is_empty() && row.get(8) == Some(HIDDEN)),
            kind,
            is_own: row.bool(11),
            state: match row.text(7) {
                "active" | "fastpath function call" => SessionState::Active,
                "idle" => SessionState::Idle,
                "idle in transaction" => SessionState::IdleInTransaction,
                "idle in transaction (aborted)" => SessionState::FailedTransaction,
                _ => SessionState::Unknown,
            },
            statement: statement.filter(|sql| !sql.is_empty()),
            wait,
            age: seconds(12).unwrap_or_default(),
            statement_age: seconds(13),
            transaction_age: seconds(14),
            state_age: seconds(15),
            blocked_by: blocked_by.collect(),
            wanted,
        });
    }
    let waits_for_nobody = |session: &ServerSession| session.blocked_by.contains(&NOBODY);
    if activity.sessions.iter().any(waits_for_nobody) {
        let rows = session.fetch(PREPARED).await?;
        // The server doesn't say which one it is.
        if let Some(row) = rows.iter().next() {
            activity.sessions.push(ServerSession {
                id: NOBODY,
                user: row.text(1).to_owned(),
                database: row.text(2).to_owned(),
                kind: "prepared transaction".into(),
                statement: Some(format!("commit prepared {}", literal(row.text(0)))),
                transaction_age: row.parse(3),
                state: SessionState::IdleInTransaction,
                ..ServerSession::default()
            });
        }
    }
    activity.hidden = is_hidden.then(|| {
        "You only see what your own sessions do. To see all, ask an administrator for: \
         GRANT pg_read_all_stats TO your role."
            .to_owned()
    });
    Ok(activity)
}

fn locked_object(kind: &str, relation: Option<&str>) -> String {
    match (kind, relation) {
        ("relation", Some(name)) => name.to_owned(),
        ("tuple", Some(name)) => format!("a row of {name}"),
        ("page" | "extend", Some(name)) => format!("a page of {name}"),
        // Whoever wants a row that was changed waits for the transaction.
        ("transactionid" | "virtualxid", _) => "the end of a transaction".to_owned(),
        ("advisory", _) => "an advisory lock".to_owned(),
        (kind, _) => kind.to_owned(),
    }
}

/// Does nothing if the number was given to another session meanwhile.
pub fn signal(function: &str, target: &ServerSession) -> Option<String> {
    (target.id != NOBODY).then(|| {
        format!(
            "select pg_catalog.{function}(pid) from pg_catalog.pg_stat_activity\n\
             where pid = {} and backend_start = {}",
            target.id,
            literal(&target.started)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_only_the_session_that_was_meant() {
        let target = ServerSession {
            id: 7,
            started: "2026-01-01 00:00:00+00".into(),
            ..ServerSession::default()
        };
        let sql = signal("pg_cancel_backend", &target).unwrap();
        assert!(sql.contains("pid = 7 and backend_start = '2026-01-01 00:00:00+00'"));
        assert_eq!(signal("pg_cancel_backend", &ServerSession::default()), None);
    }
}
