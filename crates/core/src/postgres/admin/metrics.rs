use crate::{
    QueryError, Session,
    admin::{Counters, DatabaseSize, Overview, Replica, ReplicationSlot, Sample, Scope},
};

/// One statement for everything, so that it all belongs to one moment and the
/// server has little to do.
pub async fn sample(session: &Session, scope: Scope) -> Result<Sample, QueryError> {
    let rows = session.fetch(&query(session.server().major, scope)).await?;
    let row = rows.iter().next();
    let row = row.ok_or_else(|| QueryError::new("The server returned no numbers."))?;
    let number = |column: usize| row.parse::<f64>(column);
    let whole = |column: usize| row.parse::<u64>(column).unwrap_or_default();
    let counter = |column: usize| number(column).unwrap_or_default();
    Ok(Sample {
        at: counter(0),
        active: whole(1),
        idle: whole(2),
        idle_in_transaction: whole(3),
        waiting: whole(4),
        max_connections: whole(5),
        locks_held: whole(6),
        locks_waiting: whole(7),
        counters: Counters {
            statements: None,
            commits: counter(8),
            rollbacks: counter(9),
            blocks_hit: counter(10),
            blocks_read: counter(11),
            rows_returned: counter(12),
            rows_fetched: counter(13),
            rows_inserted: counter(14),
            rows_updated: counter(15),
            rows_deleted: counter(16),
            temp_files: counter(17),
            temp_bytes: counter(18),
            deadlocks: counter(19),
            blocks_written: number(20),
            wal_bytes: number(21),
        },
        standby_delay: number(22),
    })
}

fn query(major: u32, scope: Scope) -> String {
    let (sessions, locks, databases) = match scope {
        Scope::Server => ("", "", ""),
        Scope::Database => (
            " and datname = current_database()",
            " where database = (select oid from pg_database where datname = current_database())",
            " where datname = current_database()",
        ),
    };
    // Only counted for the whole server.
    let written = match (scope, major) {
        (Scope::Database, _) => "null",
        (_, ..16) => {
            "(select buffers_checkpoint + buffers_clean + buffers_backend from pg_stat_bgwriter)"
        }
        (_, 16..18) => "(select sum(writes) from pg_stat_io where object = 'relation')",
        _ => {
            "(select sum(write_bytes) / current_setting('block_size')::int from pg_stat_io \
             where object = 'relation')"
        }
    };
    let wal = match scope {
        Scope::Database => "null",
        Scope::Server => {
            "case when pg_is_in_recovery() then pg_wal_lsn_diff(pg_last_wal_replay_lsn(), '0/0') \
             else pg_wal_lsn_diff(pg_current_wal_lsn(), '0/0') end"
        }
    };
    format!(
        "select extract(epoch from clock_timestamp()), a.*, l.*, d.*, {written}, {wal},
    case when pg_is_in_recovery() then
        extract(epoch from clock_timestamp() - pg_last_xact_replay_timestamp()) end
from (
    select count(*) filter (where state = 'active'),
        count(*) filter (where state = 'idle'),
        count(*) filter (where state like 'idle in transaction%'),
        count(*) filter (where wait_event_type = 'Lock'),
        current_setting('max_connections')::int
    from pg_stat_activity where backend_type = 'client backend'{sessions}
) a, (
    select count(*) filter (where granted), count(*) filter (where not granted)
    from pg_locks{locks}
) l, (
    select sum(xact_commit), sum(xact_rollback), sum(blks_hit), sum(blks_read),
        sum(tup_returned), sum(tup_fetched), sum(tup_inserted), sum(tup_updated),
        sum(tup_deleted), sum(temp_files), sum(temp_bytes), sum(deadlocks)
    from pg_stat_database{databases}
) d"
    )
}

/// Sizes come from reading folders, which takes a while with many files.
/// Asking for that of a database we may not enter is an error.
const SIZES: &str = "
select datname, case when has_database_privilege(oid, 'connect')
        or pg_has_role('pg_read_all_stats', 'usage')
    then pg_database_size(oid) end as size
from pg_database where datallowconn order by size desc nulls last, datname";

const SERVER: &str = "
select current_setting('server_version'),
    extract(epoch from clock_timestamp() - pg_postmaster_start_time()), pg_is_in_recovery(),
    pg_has_role('pg_read_all_stats', 'usage')";

const REPLICAS: &str = "
select application_name, coalesce(client_hostname, host(client_addr)), state, sync_state,
    pg_wal_lsn_diff(case when pg_is_in_recovery() then pg_last_wal_receive_lsn()
        else pg_current_wal_lsn() end, replay_lsn),
    extract(epoch from replay_lag)
from pg_stat_replication order by application_name, pid";

const SLOTS: &str = "
select slot_name, active,
    pg_wal_lsn_diff(case when pg_is_in_recovery() then pg_last_wal_receive_lsn()
        else pg_current_wal_lsn() end, restart_lsn)
from pg_replication_slots order by slot_name";

pub async fn overview(session: &Session) -> Result<Overview, QueryError> {
    let mut overview = Overview::default();
    let mut sees_all = true;
    if let Some(row) = session.fetch(SERVER).await?.iter().next() {
        overview.version = row.text(0).to_owned();
        overview.uptime = row.parse(1).unwrap_or_default();
        overview.is_standby = row.bool(2);
        sees_all = row.bool(3);
    }
    let rows = session.fetch(SIZES).await?;
    let sizes = rows.iter().map(|row| DatabaseSize {
        name: row.text(0).to_owned(),
        bytes: row.parse(1),
    });
    overview.databases = sizes.collect();
    let rows = session.fetch(REPLICAS).await?;
    let replicas = rows.iter().map(|row| Replica {
        name: row.text(0).to_owned(),
        client: row.text(1).to_owned(),
        state: row.text(2).to_owned(),
        sync: row.text(3).to_owned(),
        behind_bytes: row.parse(4),
        behind_seconds: row.parse(5),
    });
    overview.replicas = replicas.collect();
    let rows = session.fetch(SLOTS).await?;
    let slots = rows.iter().map(|row| ReplicationSlot {
        name: row.text(0).to_owned(),
        active: row.bool(1),
        kept_bytes: row.parse(2),
    });
    overview.slots = slots.collect();
    let is_partial = overview
        .databases
        .iter()
        .any(|database| database.bytes.is_none())
        || (!sees_all && !overview.replicas.is_empty());
    overview.hidden = is_partial.then(|| {
        "Some sizes and details need the role pg_read_all_stats. An administrator can grant it."
            .to_owned()
    });
    Ok(overview)
}
