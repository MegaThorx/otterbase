use crate::{
    admin::{
        CONNECTIONS, GrantKind, LOGIN, MembershipOption, Panel, ROWS_CHANGED, RoleAttribute,
        RoleTerms, StatementOrder, Terms, cache_hits,
    },
    chart::Unit,
};

/// Before 16, memberships had no settings of their own.
pub fn terms(major: u32) -> Terms {
    match major {
        ..16 => Terms {
            roles: RoleTerms {
                membership_options: &[],
                ..TERMS.roles
            },
            ..TERMS
        },
        _ => TERMS,
    }
}

const TERMS: Terms = Terms {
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
    indexes_note: "",
    tables_note: "Wasted space is an estimate from statistics, without large values that are \
                  kept apart.",
    not_maintainable: "Some tables belong to others. Only their owner can do something about \
                       them.",
    roles: ROLES,
};

const ROLES: RoleTerms = RoleTerms {
    attributes: &[
        LOGIN,
        RoleAttribute {
            id: "inherit",
            label: "Has the privileges of its groups",
            field: |role| &mut role.inherits,
            is_special: false,
        },
        RoleAttribute {
            id: "createdb",
            label: "May create databases",
            field: |role| &mut role.create_databases,
            is_special: false,
        },
        RoleAttribute {
            id: "createrole",
            label: "May create other roles",
            field: |role| &mut role.create_roles,
            is_special: false,
        },
        RoleAttribute {
            id: "replication",
            label: "May start replication and backups",
            field: |role| &mut role.replication,
            is_special: true,
        },
        RoleAttribute {
            id: "bypassrls",
            label: "Bypasses row security",
            field: |role| &mut role.bypasses_policies,
            is_special: true,
        },
        RoleAttribute {
            id: "superuser",
            label: "Superuser: may do everything",
            field: |role| &mut role.superuser,
            is_special: true,
        },
    ],
    kinds: &[
        (GrantKind::Database, "Database"),
        (GrantKind::Schema, "Schema"),
        (GrantKind::Table, "Table or view"),
        (GrantKind::Column, "Column"),
        (GrantKind::Sequence, "Sequence"),
        (GrantKind::Routine, "Function"),
        (GrantKind::Type, "Type"),
        (GrantKind::Language, "Language"),
        (GrantKind::ForeignWrapper, "Foreign data wrapper"),
        (GrantKind::ForeignServer, "Foreign server"),
        (GrantKind::Tablespace, "Tablespace"),
        (GrantKind::FutureTables, "Future tables"),
        (GrantKind::FutureSequences, "Future sequences"),
        (GrantKind::FutureRoutines, "Future functions"),
        (GrantKind::FutureTypes, "Future types"),
        (GrantKind::FutureSchemas, "Future schemas"),
    ],
    has_everyone: true,
    name_hint: "",
    has_comment: true,
    has_expiry: true,
    membership_options: &[
        MembershipOption {
            label: "inherits",
            field: |member| &mut member.inherit,
            is_exclusive: false,
            is_only_for_logins: false,
        },
        MembershipOption {
            label: "may become it",
            field: |member| &mut member.set,
            is_exclusive: false,
            is_only_for_logins: false,
        },
    ],
    has_grant_options: true,
    no_password: "no password",
    remove_password: "Remove the password",
    weak_password: "password is kept as MD5, which is easy to break: set it again",
    has_owners: true,
    only_members: false,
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
