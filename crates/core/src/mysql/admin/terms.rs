use crate::{
    admin::{CONNECTIONS, Panel, ROWS_CHANGED, StatementOrder, Terms, cache_hits},
    chart::Unit,
};

pub const MYSQL: Terms = Terms {
    panels: &PANELS,
    throughput: ("Statements", |rates| rates.statements.unwrap_or_default()),
    // The server counts all of this for itself as a whole.
    has_database_scope: false,
    no_replicas: "No replicas.",
    statement_orders: &[
        StatementOrder::TotalTime,
        StatementOrder::MeanTime,
        StatementOrder::MaxTime,
        StatementOrder::Calls,
        StatementOrder::Rows,
        StatementOrder::RowsRead,
        StatementOrder::WithoutIndex,
        StatementOrder::DiskTables,
    ],
    explains_without_values: false,
    has_dead_rows: false,
    tables_note: "Rows are an estimate. Wasted is what the file of a table holds for later, \
                  without the few MB that InnoDB always keeps. Tables that share one file all \
                  show the same.",
    not_maintainable: "",
};

/// It keeps no example of a statement, and there is nothing else to say.
pub const MARIADB: Terms = MYSQL;

const PANELS: [Panel; 9] = [
    CONNECTIONS,
    Panel::new(
        "Statements per second",
        "Statements that clients sent, and transactions that they ended themselves",
        &[
            ("statements", |_, rates| rates?.statements),
            ("commits", |_, rates| Some(rates?.commits)),
            ("rollbacks", |_, rates| Some(rates?.rollbacks)),
        ],
    ),
    cache_hits("Reads that InnoDB answered from its buffer pool. Others came from the disk"),
    Panel::new(
        "Rows read per second",
        "Rows that scans of whole tables went through, and rows that were found by an index",
        &[
            ("scanned", |_, rates| Some(rates?.rows_returned)),
            ("by index", |_, rates| Some(rates?.rows_fetched)),
        ],
    ),
    ROWS_CHANGED,
    Panel::new(
        "Pages per second",
        "Pages that weren't in the buffer pool, and those written back",
        &[
            ("read", |_, rates| Some(rates?.blocks_read)),
            ("written", |_, rates| rates?.blocks_written),
        ],
    ),
    Panel::new(
        "Locks",
        "Rows that open transactions have locked, and sessions that wait for a lock",
        &[
            ("locked rows", |sample, _| Some(sample.locks_held as f64)),
            ("waiting", |sample, _| Some(sample.locks_waiting as f64)),
        ],
    ),
    Panel::new(
        "Temporary tables on the disk per second",
        "Made for sorting and grouping because they didn't fit into memory",
        &[("created", |_, rates| Some(rates?.temp_files))],
    ),
    Panel::new(
        "Redo log",
        "The log of changes that InnoDB needs after a crash",
        &[("written", |_, rates| rates?.wal_bytes)],
    )
    .unit(Unit::BytesPerSecond),
];
