use std::collections::HashMap;

use super::{if_allowed, is_maria};
use crate::{
    QueryError, Rows, Session,
    admin::{Counters, DatabaseSize, Overview, Replica, Sample},
};

const COUNTERS: &str = "
show global status where variable_name in ('Threads_connected', 'Threads_running', 'Questions',
    'Com_commit', 'Com_rollback', 'Innodb_buffer_pool_read_requests', 'Innodb_buffer_pool_reads',
    'Innodb_pages_written', 'Handler_read_rnd_next', 'Handler_read_key', 'Handler_read_next',
    'Handler_read_prev', 'Handler_read_first', 'Handler_read_last', 'Innodb_rows_inserted',
    'Innodb_rows_updated', 'Innodb_rows_deleted', 'Handler_write', 'Handler_update',
    'Handler_delete', 'Created_tmp_disk_tables', 'Innodb_os_log_written', 'Innodb_deadlocks',
    'Innodb_row_lock_current_waits')";

/// Those that only wait between two statements, and how much is locked.
const TRANSACTIONS: &str = "
select coalesce(sum(p.command = 'Sleep'), 0), coalesce(sum(t.trx_rows_locked), 0)
from information_schema.innodb_trx t
join information_schema.processlist p on p.id = t.trx_mysql_thread_id";

/// Waiting for a table or another object, which isn't counted above.
const WAITING: &str = "
select unix_timestamp(now(6)), @@max_connections,
    (select count(*) from information_schema.processlist
     where state like 'Waiting for%lock' and command <> 'Daemon')";

pub async fn sample(session: &Session) -> Result<Sample, QueryError> {
    let status = names(&session.fetch(COUNTERS).await?);
    let counted = |name: &str| status.get(name).and_then(|text| text.parse::<f64>().ok());
    let number = |name: &str| counted(name).unwrap_or_default();
    // MariaDB only counts them for all engines.
    let either = |name: &str, other: &str| counted(name).unwrap_or_else(|| number(other));
    let transactions = if_allowed(session, TRANSACTIONS).await?.unwrap_or_default();
    let row = transactions.iter().next();
    let of_transactions = |column| {
        let number = row.as_ref().and_then(|row| row.parse::<f64>(column));
        number.unwrap_or_default() as u64
    };
    let rows = session.fetch(WAITING).await?;
    let row = rows.iter().next();
    let row = row.ok_or_else(|| QueryError::new("The server returned no numbers."))?;
    let waiting =
        number("Innodb_row_lock_current_waits") as u64 + row.parse::<u64>(2).unwrap_or_default();
    let (connected, active) = (number("Threads_connected"), number("Threads_running"));
    let resting = (connected - active).max(0.) as u64;
    let idle_in_transaction = of_transactions(0).min(resting);
    let by_index = [
        "Handler_read_key",
        "Handler_read_next",
        "Handler_read_prev",
        "Handler_read_first",
        "Handler_read_last",
    ];
    Ok(Sample {
        at: row.parse(0).unwrap_or_default(),
        active: active as u64,
        idle: resting - idle_in_transaction,
        idle_in_transaction,
        waiting,
        max_connections: row.parse(1).unwrap_or_default(),
        locks_held: of_transactions(1),
        locks_waiting: waiting,
        counters: Counters {
            statements: counted("Questions"),
            commits: number("Com_commit"),
            rollbacks: number("Com_rollback"),
            blocks_hit: (number("Innodb_buffer_pool_read_requests")
                - number("Innodb_buffer_pool_reads"))
            .max(0.),
            blocks_read: number("Innodb_buffer_pool_reads"),
            blocks_written: counted("Innodb_pages_written"),
            rows_returned: number("Handler_read_rnd_next"),
            rows_fetched: by_index.iter().map(|name| number(name)).sum(),
            rows_inserted: either("Innodb_rows_inserted", "Handler_write"),
            rows_updated: either("Innodb_rows_updated", "Handler_update"),
            rows_deleted: either("Innodb_rows_deleted", "Handler_delete"),
            temp_files: number("Created_tmp_disk_tables"),
            temp_bytes: 0.,
            deadlocks: number("Innodb_deadlocks"),
            wal_bytes: counted("Innodb_os_log_written"),
        },
        standby_delay: None,
    })
}

/// Of a statement that returns a name and a value in each row.
fn names(rows: &Rows) -> HashMap<String, String> {
    let pairs = rows.iter();
    pairs
        .map(|row| (row.text(0).to_owned(), row.text(1).to_owned()))
        .collect()
}

/// An empty database has no tables that would list it.
const SIZES: &str = "
select s.schema_name, coalesce(sum(t.data_length + t.index_length), 0) as size
from information_schema.schemata s
left join information_schema.tables t on t.table_schema = s.schema_name
where s.schema_name not in ('information_schema', 'performance_schema')
group by s.schema_name order by size desc, s.schema_name";

/// Those that read the log of changes right now.
const REPLICAS: &str = "
select user, host, state from information_schema.processlist
where command in ('Binlog Dump', 'Binlog Dump GTID') order by id";

pub async fn overview(session: &Session) -> Result<Overview, QueryError> {
    let uptime = session.fetch("show global status like 'Uptime'").await?;
    let sizes = session.fetch(SIZES).await?;
    let sizes = sizes.iter().map(|row| DatabaseSize {
        name: row.text(0).to_owned(),
        bytes: row.parse(1),
    });
    let mut overview = Overview {
        version: session.server().version.clone(),
        uptime: uptime
            .iter()
            .next()
            .and_then(|row| row.parse(1))
            .unwrap_or_default(),
        databases: sizes.collect(),
        ..Overview::default()
    };
    let rows = session.fetch(REPLICAS).await?;
    let replicas = rows.iter().map(|row| Replica {
        name: row.text(0).to_owned(),
        client: row.text(1).to_owned(),
        state: row.text(2).to_owned(),
        sync: "reads the binary log".into(),
        ..Replica::default()
    });
    overview.replicas = replicas.collect();
    let status = match is_maria(session.server()) {
        true => "show all slaves status",
        false => "show replica status",
    };
    let sources = if_allowed(session, status).await?;
    if let Some(rows) = &sources {
        overview.is_standby = !rows.is_empty();
        let places: Vec<_> = rows
            .columns()
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        for row in rows.iter() {
            let field = |names: [&str; 2]| {
                let place = places.iter().position(|column| names.contains(column));
                place.and_then(|place| row.get(place)).unwrap_or_default()
            };
            let runs = [
                field(["Replica_IO_Running", "Slave_IO_Running"]),
                field(["Replica_SQL_Running", "Slave_SQL_Running"]),
            ];
            let problem = [
                field(["Last_IO_Error", "Last_IO_Error"]),
                field(["Last_SQL_Error", "Last_SQL_Error"]),
            ];
            overview.sources.push(Replica {
                name: field(["Source_Host", "Master_Host"]).to_owned(),
                state: match runs {
                    ["Yes", "Yes"] => "running".into(),
                    _ => "stopped".into(),
                },
                sync: problem
                    .into_iter()
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" "),
                behind_seconds: field(["Seconds_Behind_Source", "Seconds_Behind_Master"])
                    .parse()
                    .ok(),
                ..Replica::default()
            });
        }
    }
    overview.hidden = sources.is_none().then(|| {
        "To see locked rows, open transactions, and replication, ask an administrator for: GRANT \
         PROCESS, REPLICATION CLIENT ON *.* TO your user (SLAVE MONITOR on MariaDB)."
            .to_owned()
    });
    Ok(overview)
}
