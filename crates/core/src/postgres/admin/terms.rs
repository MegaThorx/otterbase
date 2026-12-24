use crate::{
    admin::{CONNECTIONS, Panel, ROWS_CHANGED, StatementOrder, Terms, cache_hits},
    chart::Unit,
};

pub const TERMS: Terms = Terms {
    panels: &PANELS,
    throughput: ("Transactions", |rates| rates.commits + rates.rollbacks),
    has_database_scope: true,
    no_replicas: "No replicas and no replication slots.",
    statement_orders: &[
        StatementOrder::TotalTime,
        StatementOrder::MeanTime,
        StatementOrder::MaxTime,
        StatementOrder::Calls,
        StatementOrder::Rows,
        StatementOrder::BlocksRead,
        StatementOrder::TempBlocks,
    ],
    explains_without_values: true,
    has_dead_rows: true,
    tables_note: "Wasted space is an estimate from statistics, without large values that are \
                  kept apart.",
    not_maintainable: "Some tables belong to others. Only their owner can do something about \
                       them.",
    blocks: "Blocks of 8 kB",
};

const PANELS: [Panel; 9] = [
    CONNECTIONS,
    Panel::new(
        "Transactions per second",
        "Transactions that were committed or rolled back",
        &[
            ("committed", |_, rates| Some(rates?.commits)),
            ("rolled back", |_, rates| Some(rates?.rollbacks)),
        ],
    ),
    cache_hits(
        "Blocks that PostgreSQL found in its own memory. Others came from the system's cache or \
         the disk",
    ),
    Panel::new(
        "Rows read per second",
        "Rows that scans went through, and rows that were found by an index",
        &[
            ("scanned", |_, rates| Some(rates?.rows_returned)),
            ("fetched", |_, rates| Some(rates?.rows_fetched)),
        ],
    ),
    ROWS_CHANGED,
    Panel::new(
        "Blocks per second",
        "Blocks of 8 kB that weren't in the cache, and those written back",
        &[
            ("read", |_, rates| Some(rates?.blocks_read)),
            ("written", |_, rates| rates?.blocks_written),
        ],
    ),
    Panel::new(
        "Locks",
        "Locks that sessions have, and those they wait for",
        &[
            ("held", |sample, _| Some(sample.locks_held as f64)),
            ("waited for", |sample, _| Some(sample.locks_waiting as f64)),
        ],
    ),
    Panel::new(
        "Temporary files",
        "What sorts and hashes wrote to the disk because it didn't fit into work_mem. Counted \
         when a statement ends",
        &[("written", |_, rates| Some(rates?.temp_bytes))],
    )
    .unit(Unit::BytesPerSecond),
    Panel::new(
        "Write-ahead log",
        "The log of all changes, which replicas and backups read",
        &[("written", |_, rates| rates?.wal_bytes)],
    )
    .unit(Unit::BytesPerSecond)
    .global(),
];
